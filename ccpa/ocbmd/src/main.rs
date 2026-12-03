//! ocbmd — box-side OCBM daemon (Rust, armv7/musl). Owns `/dev/usb_accessory` and
//! multiplexes CTRL (handshake and session), CONSOLE (root PTY over bulk), FILE (verified file
//! push and pull), MGMT, LOG, and the CarPlay A/V, input and mic seams to carplayd. See
//! ../../docs/carplay/01_OCBM_PROTOCOL.md.

use ocbm_proto as p;
use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{IoSlice, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod edmac;
mod jffs2;
mod mdns;
mod meta;
mod scan;
mod setup;
mod wifi;
mod wpa;

use wifi::Via;

const ACC_DEV: &str = "/dev/usb_accessory";

/// carplayd's local HID-input ingest (task #20). ocbmd relays each CH_INPUT sub-frame here, length-
/// prefixed, and carplayd turns it into an encrypted `hidSendReport` to the iPhone. Lazy-connected; a
/// failed write drops the socket so the next event reconnects (carplayd restarts per session).
const INPUT_INGEST_ADDR: &str = "127.0.0.1:9110";

/// carplayd's local mic-uplink ingest seam. ocbmd relays each CH_MIC payload here as `mic <len>\n<pcm>`
/// and reads the `uplink on <rate> <ch>` / `uplink off` back-channel, which it re-emits to the host as
/// CH_CTRL CT_UPLINK so the app gates mic capture on the real type-100 `input` SETUP edge. Bidirectional
/// + non-blocking so it slots into the poll loop; a write error drops the socket to reconnect next chunk.
const MIC_INGEST_ADDR: &str = "127.0.0.1:9112";

/// What a pollfd slot represents, so the poll loop can dispatch after `poll()`.
#[derive(Clone, Copy)]
enum Kind {
    Acc,    // the reader thread's pipe: what the host sent ([`start_acc_relay`])
    AccOut, // the writer thread's pipe: room for output, or POLLERR once that thread has ended
    LinkWake,   // the Wi-Fi listener's pipe: an authenticated connection is waiting (wifi.rs)
    SetupWake,  // the set-up listener's pipe: a set-up exchange completed (setup.rs, M3)
    Link(usize), // a Wi-Fi link's pipe: what its host sent (index into `Daemon::wifi.links`)
    Pty,
    Mic,             // the mic-uplink seam to carplayd (readable: `uplink on/off` back-channel)
    AvListen(usize), // a local A/V seam listener (index into av_listeners)
    AvConn(usize),   // an accepted A/V seam connection (index into av_conns)
}

/// An in-progress CH_FILE push. Bytes land in a `.ocbm.part` temp; on a verified close
/// the temp is chmod'd and atomically renamed onto `path`, so a failed/aborted transfer
/// never leaves a half-written or non-executable binary in place.
struct FileXfer {
    f: File,
    path: String,
    tmp: String,
    mode: u32,
    crc: u32, // running CRC (seed p::CRC32_INIT), finalized at close
    size: u32,
}

/// CH_FILE receive state machine (one active transfer). Kept separate from the poll loop
/// so it can be driven directly in tests. `on_frame` returns `Some((status, crc, size))`
/// to send a FILE_ACK, or `None` for a silently-accepted data chunk.
#[derive(Default)]
struct FileState {
    cur: Option<FileXfer>,
}

impl FileState {
    fn on_frame(&mut self, pl: &[u8]) -> Option<(u8, u32, u32)> {
        match pl.first().copied() {
            Some(p::FILE_OPEN) => {
                if pl.len() < 5 {
                    return Some((p::FILE_ERR_OPEN, 0, 0));
                }
                // Mask off setuid/setgid/sticky bits: the file mode comes from the (trusted-but-still
                // untrusted-input) host, and a setuid-root binary written anywhere would be full remote
                // root. Keep only the standard rwx permission bits.
                let mode = u32::from_le_bytes([pl[1], pl[2], pl[3], pl[4]]) & 0o777;
                let path = match std::str::from_utf8(&pl[5..]) {
                    // Reject path traversal / relative escapes; deploys use absolute paths under the rootfs.
                    Ok(s) if !s.is_empty() && !s.contains("..") && s.starts_with('/') => {
                        s.to_string()
                    }
                    _ => return Some((p::FILE_ERR_OPEN, 0, 0)),
                };
                // discard any prior temp before starting a new one
                if let Some(old) = self.cur.take() {
                    let _ = std::fs::remove_file(&old.tmp);
                }
                let tmp = format!("{}.ocbm.part", path);
                match OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&tmp)
                {
                    Ok(f) => {
                        self.cur = Some(FileXfer {
                            f,
                            path,
                            tmp,
                            mode,
                            crc: p::CRC32_INIT,
                            size: 0,
                        });
                        Some((p::FILE_OK, 0, 0))
                    }
                    Err(_) => Some((p::FILE_ERR_OPEN, 0, 0)),
                }
            }
            Some(p::FILE_DATA) => {
                let data = &pl[1..];
                let failed = match self.cur.as_mut() {
                    Some(fx) => {
                        if fx.f.write_all(data).is_ok() {
                            fx.crc = p::crc32_update(fx.crc, data);
                            fx.size = fx.size.wrapping_add(data.len() as u32);
                            false
                        } else {
                            true
                        }
                    }
                    None => return Some((p::FILE_ERR_NOFILE, 0, 0)),
                };
                if failed {
                    if let Some(fx) = self.cur.take() {
                        let _ = std::fs::remove_file(&fx.tmp);
                    }
                    Some((p::FILE_ERR_WRITE, 0, 0))
                } else {
                    None // accepted, no per-chunk ack (keeps the pipe full)
                }
            }
            Some(p::FILE_CLOSE) => {
                let mut fx = match self.cur.take() {
                    Some(x) => x,
                    None => return Some((p::FILE_ERR_NOFILE, 0, 0)),
                };
                // A truncated close carries no verifiable crc/size — reject. The old (0,0)
                // default let a malformed close verify an empty transfer as FILE_OK.
                if pl.len() < 9 {
                    let _ = std::fs::remove_file(&fx.tmp);
                    return Some((p::FILE_ERR_VERIFY, p::crc32_final(fx.crc), fx.size));
                }
                let (exp_crc, exp_size) = (
                    u32::from_le_bytes([pl[1], pl[2], pl[3], pl[4]]),
                    u32::from_le_bytes([pl[5], pl[6], pl[7], pl[8]]),
                );
                let got_crc = p::crc32_final(fx.crc);
                let got_size = fx.size;
                let durable = fx.f.flush().is_ok() && fx.f.sync_all().is_ok();
                drop(fx.f); // close before rename
                if got_crc == exp_crc && got_size == exp_size && durable {
                    let _ =
                        std::fs::set_permissions(&fx.tmp, std::fs::Permissions::from_mode(fx.mode));
                    if std::fs::rename(&fx.tmp, &fx.path).is_ok() {
                        Some((p::FILE_OK, got_crc, got_size))
                    } else {
                        let _ = std::fs::remove_file(&fx.tmp);
                        Some((p::FILE_ERR_WRITE, got_crc, got_size))
                    }
                } else {
                    let _ = std::fs::remove_file(&fx.tmp);
                    Some((p::FILE_ERR_VERIFY, got_crc, got_size))
                }
            }
            _ => None,
        }
    }
}

struct Daemon {
    /// Where frames go to the host: the writer thread's pipe, which it copies onto `/dev/usb_accessory`
    /// ([`start_acc_relay`]); non-blocking, with a real POLLOUT. `/dev/null` in the tests.
    acc: File,
    seq: u32,
    ptm: Option<File>,
    file: FileState,
    // Local A/V ingest seam: the box AirPlay session (carplayd / AvSession) connects to these local
    // ports and streams A/V; ocbmd muxes each onto its OCBM channel to the host app. The reusable
    // box-session -> ocbmd -> OCBM path (payload is decoded now via AvSession; encrypted later).
    av_listeners: Vec<(TcpListener, u16)>, // (listener, target OCBM channel)
    // (accepted stream, target OCBM channel, FRESH). `fresh` is true until the first byte from that
    // connection has been forwarded; that first frame carries `F_NEW_SOURCE` so the host drops whatever
    // partial message the PREVIOUS producer on the same channel left in its reassembly buffer. A
    // re-SETUP reconnects the seam and the old producer is dropped WITHOUT draining (see the `av_new`
    // handling), so without this the new producer's first bytes land mid-message and the host's
    // byte-stream reassembly for that channel desyncs permanently. Connection lifecycle only — the seam
    // payload is still forwarded byte-for-byte untouched (box forwards, app processes).
    av_conns: Vec<(TcpStream, u16, bool)>,
    out_hi: OutQueue, // priority output FIFO: CTRL (reliable, latency-sensitive)
    out_console: OutQueue,                        // CH_CONSOLE — drained AFTER A/V so a console flood can't starve it (audit B3)
    // LIVE A/V — one queue PER stream so each video seam's read-gate keys on ITS OWN backlog, not a
    // shared one. A single shared FIFO coupled the two video streams + audio: the low-rate cluster
    // (:9005) / audio kept it non-empty, so the main 4K seam was almost never read → ~2fps + stalls
    // (audit 2026-07-12 H1). Separate queues + per-stream gating (see the poll loop) fix that; audio is
    // never gated and drains first so it never waits behind a video frame.
    out_video: OutQueue,                          // CH_VIDEO (main screen)
    out_alt_video: OutQueue,                      // CH_ALT_VIDEO (cluster / type-111)
    out_tunnel: OutQueue,                         // CH_TUNNEL (route A's proxy tunnel: read-gated, never dropped)
    out_audio: OutQueue,                          // CH_MEDIA_AUDIO + CH_ALT_AUDIO (never gated)
    out_log: OutQueue, // CH_LOG — below CONSOLE, above bulk: diagnostics must never delay the
    // control plane, A/V, or an interactive rescue console, but they should still beat a file pull.
    out_lo: OutQueue,                             // bulk output FIFO: FILE (reliable)
    /// Universal-log tailer (`/tmp/box.log` -> CH_LOG). Off until the host sends `CT_LOG_CTL`.
    log: LogTail,
    /// Which queue is resting MID-FRAME on the shared accessory fd, if any. While set, that queue must
    /// be finished to a frame boundary before any other queue writes — see `drain` (frame splicing).
    wire_owner: Option<Wire>,
    av_dropped: u64, // live-A/V frames dropped at the OOM backstop (queue hit OUT_QUEUE_CAP). Video is
    // gated so it cannot reach the cap; in practice this only ever counts audio.
    av_backpressured: bool, // currently over the A/V queue cap (for transition-only logging)
    lo_dropped: u64,        // reliable-bulk frames dropped because out_lo hit its OOM cap
    lo_capped: bool,        // currently over the out_lo cap (for transition-only logging)
    lo_resync: bool, // dropping bulk frames until the next F_SOM after a mid-message cap-clear (#567)
    last_phone_check: Option<std::time::Instant>, // throttle the /tmp/phone_present stat (#673)
    // Session presence (docs/carplay/02_SESSION_LIFECYCLE.md lifecycle): the host app SUBSCRIBEs + HEARTBEATs; a watchdog declares
    // it gone if beats stop. `present` is the cross-process signal (also mirrored to /tmp/host_present)
    // that carplayd will read to gate advertising + drive teardown.
    subscribed: bool,
    last_hb: Option<std::time::Instant>,
    present: bool,
    /// When a `CT_HEARTBEAT` from an UNSUBSCRIBED host was last answered with a `SEV_HOST_GONE`
    /// nudge (see the `CT_HEARTBEAT` arm in `handle`). None = not since the last SUBSCRIBE.
    hb_unsub_nudged_at: Option<std::time::Instant>,
    /// Who the host says it is: an optional UTF-8 label carried after the nonce in CT_HELLO.
    ///
    /// The nonce distinguishes host PROCESSES; it says nothing about what KIND of host they are
    /// (Carlink, `ocbm-host`, other bench tooling). Purely diagnostic: nothing gates on it, and an
    /// absent label reads exactly as it always did.
    host_name: Option<String>,
    /// When the host's last frame came, for the line a host speaking after a silence gets ([`HOST_SILENCE`]).
    last_frame: Option<Instant>,
    /// Last host instance nonce seen in CT_HELLO (see `ocbm_proto::CT_HELLO`). None until a host that
    /// supplies one connects; 0 is never stored (older hosts opt out by sending it).
    host_instance: Option<u32>,
    /// Set when a HELLO arrives with a DIFFERENT instance nonce while we still believe a host is
    /// present — i.e. the previous host died without CT_STOP and this is its replacement. Consumed by
    /// the next CT_SUBSCRIBE, which owes the presence re-arm that host's CT_STOP never sent.
    host_replaced: bool,
    /// Set when a HELLO arrives while a session is live and it is NOT a replacement: the same host's
    /// link was rebuilt (a USB blip; on a head unit, the bridge app restarting for its own update), and
    /// the host's A/V reassembly and per-stream keys went with the old link. carplayd's seams to this
    /// daemon outlive that, so nothing would hand the keys again. Consumed by the next CT_SUBSCRIBE,
    /// which re-keys the A/V seams when presence never dropped (`rekey_av`). Device-proven need
    /// (10 Nov, bridge-update bench): audio came back, video stayed undecryptable until a Carlink restart.
    host_reattached: bool,
    /// Close the keyed A/V producers after this dispatch pass ([`Daemon::rekey_av_seams`]). Deferred
    /// because `handle` runs inside the pass, whose `Kind::AvConn(idx)` entries index `av_conns`.
    rekey_av: bool,
    /// When to restore `/tmp/host_present` to 1 after a silent re-arm. See [`REARM_HOLD`].
    rearm_deadline: Option<std::time::Instant>,
    /// When `/tmp/host_present` was last written 0 because presence actually DROPPED (`CT_STOP` or
    /// heartbeat loss — not the `rearm_presence_silently` dip, which never lowers `present`).
    ///
    /// The supervisor is EDGE-triggered on that flag at 1 Hz, so a 0 it never sampled is a 0 that
    /// never happened. Read once, by the `CT_SUBSCRIBE` raise, to decide whether the GONE edge has
    /// been visible long enough to raise the flag now or has to be held. See `raise_presence`.
    present_cleared_at: Option<std::time::Instant>,
    cfg: Vec<u8>, // last host-pushed YAML config — EPHEMERAL, per session, never persisted (docs/carplay/02_SESSION_LIFECYCLE.md)
    input_sock: Option<TcpStream>, // lazy connection to carplayd's HID-input ingest (task #20)
    input_fwd: u64, // count of HID input events relayed (observability)
    input_dropped: u64, // count of HID input events dropped (bad size / no seam / failed send)
    mic_sock: Option<TcpStream>, // lazy bidirectional connection to carplayd's mic-uplink seam (CH_MIC)
    mic_rx: Vec<u8>, // partial-line buffer for the mic seam's `uplink on/off` back-channel
    /// True between the `uplink on` we relayed to the host and the matching `uplink off`. When the
    /// seam drops in that window (peer closed after its `uplink off` raced our next PCM write, poll
    /// HUP, read error) the OFF is synthesized to the host: a seam owner that is gone cannot be
    /// consuming mic audio, and without this the app kept a hot mic for 45 min after a hangup
    /// (measured 2026-09-04).
    mic_uplink_on: bool,
    mic_fwd: u64,    // count of mic PCM chunks relayed (observability)
    phone_state: Option<bool>, // last phone-on-bus state mirrored to the host (None = not yet read)
    // Wireless SSP Numeric-Comparison pairing code mirrored to the host (ssp_agent writes /tmp/pairing_code
    // during pairing; None = not yet read, Some("") = cleared/hidden, Some("418926") = show it).
    pairing_code: Option<String>,
    /// Last phone identity JSON forwarded, so only CHANGES go on the wire. None = not yet read.
    phone_ident: Option<String>,
    /// When carplayd last wrote `/tmp/phone_identity`: a rewrite is a new session, even with the same phone.
    phone_ident_written: Option<std::time::SystemTime>,
    last_phone_ident_check: Option<std::time::Instant>,
    /// When [`Daemon::forget_pending_tick`] last looked.
    last_forget_check: Option<Instant>,
    /// Last BT phase forwarded, so only CHANGES go on the wire.
    bt_phase: Option<u8>,
    /// Last `CT_BOX_HEALTH` bitmask sent. None until the first tick, and reset on a fresh SUBSCRIBE
    /// so a newly attached host is told the current health without waiting for it to change.
    box_health: Option<u8>,
    /// Handle on the `bt_probe` thread's published samples. The ONLY way the dispatch loop learns
    /// anything about the controller — see [`BtProbe`] for the hang that forced it off this thread.
    bt: std::sync::Arc<BtProbe>,
    /// Throttle for [`Daemon::box_health_tick`]. Reading it costs a /proc walk, so it is sampled at
    /// a much lower rate than the file-backed mirrors next to it.
    last_box_health_check: Option<std::time::Instant>,
    last_pairing_check: Option<std::time::Instant>,
    last_bt_phase_check: Option<std::time::Instant>,
    /// Last projection mode (`PM_*`) forwarded, so only CHANGES go on the wire. None = not yet read.
    proj_mode: Option<u8>,
    last_proj_mode_check: Option<std::time::Instant>,
    /// Throttle for the periodic health line. See [`Daemon::health_tick`].
    last_health_log: Option<std::time::Instant>,
    /// A host's HELLO has arrived ([`HEARD_FILE`]), and a frame after it ([`ANSWERED_FILE`]). Read from
    /// those files at start ([`host_frames_on_record`]), so a restarted ocbmd carries on from the last.
    heard: bool,
    answered: bool,
    /// The Wi-Fi link (wifi.rs): which transport's host holds the box, the listener, the links. Inert while no link
    /// is set up: `acc` is then USB's output for good, as in 2.7.1.
    wifi: wifi::Side,
    /// M2: the CarPlay session this adapter started with no host ([`Daemon::self_session_start`]). None: every session
    /// is a host's, as in 2.7.1.
    selfs: Option<SelfSession>,
    /// An attach to a running self-started session wants its live CT_PROJ_MODE after the replay (the attach signal,
    /// notes/carlink.md 9): [`Daemon::proj_mode_tick`] sends it once.
    attach_live: bool,
    /// M3: the set-up network's window (setup.rs). Over (inert) on an adapter with the link set up.
    setup: setup::Setup,
    /// Wi-Fi mode: the session's latest metadata records, for a host that SUBSCRIBEs over a running session (meta.rs).
    meta_keep: meta::MetaKeep,
    /// MGMT_WIFI_SCAN (scan.rs): the networks the station hears. Idle unless a host asked.
    scan: scan::Scan,
}

/// M2 (the owner's word, 23 Nov 2026): a CarPlay session an adapter with the Wi-Fi link set up starts at power-up with
/// no host. Presence is held by the adapter itself (`/tmp/host_present` = 1), so the supervisor's session start runs as
/// for a host: Bluetooth up and connectable, the bonded phones paged, the AP, carplayd. With no host holding the box
/// the output is a sink: the video is parked (carplayd's seams drain, nothing waits for a host). A host that SUBSCRIBEs
/// attaches: fresh A/V keys and a keyframe through the reattach path's re-key, or a restart when its config differs.
struct SelfSession {
    started: Instant,
    /// The config the session runs with (the kept copy of the last host's, or a later host's).
    cfg: Vec<u8>,
    /// A host is attached to it now.
    attached: bool,
    /// When the last attached host left; the hold runs from there.
    left: Option<Instant>,
    /// It started again once on the hotspot's channel (ADDENDUM 9, [`Daemon::self_session_tick`]); never twice.
    moved: bool,
    /// When the keeper's state was last read for that.
    looked: Option<Instant>,
}

/// ADDENDUM 9 (the hotspot mode): how often a self-started session with no host reads the keeper's state for the
/// hotspot heard on a channel other than the AP's, and how old (s) the keeper's word may be.
const SELF_MOVE_LOOK: Duration = Duration::from_secs(2);
const SELF_MOVE_FRESH: u64 = 30;

/// A self-started session ends when no host has attached this long after it started...
const SELF_FIRST_WAIT: Duration = Duration::from_secs(180);
/// ...or this long after its last host left. The phone is in CarPlay all the while, its audio going to nobody, so the
/// holds bridge a Carlink restart, a hotspot or Wi-Fi blip or the head unit's own start, and no more.
const SELF_HOLD: Duration = Duration::from_secs(60);
/// Set when a self-started session ended for want of a host: none starts again this boot (tmpfs).
#[cfg(not(test))]
const SELF_OVER_FILE: &str = "/tmp/ocbmd_self_session_over";
#[cfg(test)]
const SELF_OVER_FILE: &str = "/tmp/ocbmd_selftest_self_session_over";
/// The last host's SUBSCRIBE config, kept on flash while the Wi-Fi link is set up: the self-started session runs with
/// it, so its video is shaped for the head unit that will attach. Removed with the link.
#[cfg(not(test))]
const SESSION_CFG_FILE: &str = "/etc/ocbm/wifi_session.yaml";
#[cfg(test)]
const SESSION_CFG_FILE: &str = "/tmp/ocbmd_selftest_wifi_session.yaml";
/// The owner's off switch for M2, on flash; the bench's is box_common::bench_switch("wifi_selfstart_off").
#[cfg(not(test))]
const SELF_OFF_FILE: &str = "/etc/ocbm/wifi_selfstart_off";
#[cfg(test)]
const SELF_OFF_FILE: &str = "/tmp/ocbmd_selftest_no_such_wifi_selfstart_off";

/// Whether a config says `wireless: false` (the supervisor's own reading of it, cfg_snapshot).
fn cfg_wireless_off(cfg: &[u8]) -> bool {
    String::from_utf8_lossy(cfg).lines().any(|l| {
        let l = l.trim().to_ascii_lowercase();
        l.strip_prefix("wireless:").is_some_and(|v| v.trim_start().starts_with("false"))
    })
}

/// What [`Daemon::admit`] says of a host frame, in Wi-Fi mode.
#[derive(Debug, PartialEq, Eq)]
enum Admit {
    /// Its transport holds the box (now): handle it.
    Take,
    /// Another host holds the box: not handled (a Wi-Fi link is closed for it, a USB frame dropped).
    Refuse(&'static str),
}

/// Host-presence heartbeat grace: if a subscribed host misses beats for this long, it is declared gone.
/// Host beats ~1/s. Widened 3s→10s (QC #428): 3s is 3-5x tighter than the adapter ground truth and its
/// expiry is maximally destructive (drops the subscription + ephemeral config, forcing a full
/// re-SUBSCRIBE + session rebuild). A macOS host can miss several consecutive beats to App-Nap / a brief
/// USB stall without the session actually being dead; 10s absorbs that while still bounding a truly-gone
/// host well under any user-perceptible hang.
const HEARTBEAT_GRACE: Duration = Duration::from_secs(10);

/// Re-nudge cadence for a host that heartbeats WITHOUT having SUBSCRIBEd this daemon (2026-09-05).
/// The first such beat is answered immediately (log + `SEV_HOST_GONE`); a host that still has not
/// re-SUBSCRIBEd after this long is nudged again, so an app whose first re-SUBSCRIBE write failed is
/// not stranded, while a 1 Hz heartbeat can never turn this into a 1 Hz log line.
const HB_UNSUBSCRIBED_NUDGE: Duration = Duration::from_secs(30);

/// Where carplayd publishes the connected phone's identity (mirrors `receiver::session`'s constant;
/// ocbmd does not link that crate).
const PHONE_IDENT_FILE: &str = "/tmp/phone_identity";

/// How long `/tmp/host_present` must read 0 for the supervisor to SEE the re-arm edge.
///
/// The supervisor is a shell loop that polls the flag about once a second, so a false->true flip
/// written back-to-back is invisible to it — measured: the host reconnected cleanly and projection
/// never came back, because the edge the supervisor re-ARMs on never appeared. Two seconds clears one
/// poll interval with margin. Host-facing presence is NOT affected: `self.present` stays true
/// throughout, because the host really is present.
const REARM_HOLD: Duration = Duration::from_secs(2);

/// Cadence of the periodic health line while a host is subscribed. Long enough that it is not what
/// a captured log is mostly made of, short enough that a queue which has been backed up for a while
/// shows up in one.
const HEALTH_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// Ceiling on the reliable output queues (`out_hi`/`out_lo`). Far above normal control/bulk traffic
/// (frames are small and infrequent) but far below the ~123 MB no-swap box's OOM point — a stalled host
/// reader or a console flood can't grow these without bound. The same cap also backstops the live-A/V
/// queues, where it is an OOM guard rather than a drop policy — video is gated on its own backlog so it
/// cannot reach the cap; ungated audio can, after a multi-second stall.
const OUT_QUEUE_CAP: usize = 1 << 20; // 1 MiB

/// The box's universal log: everything that is NOT parsed by another process appends here with
/// `O_APPEND` (the run scripts redirect stdout/stderr into it, ocbmd's own included). `/tmp` is
/// tmpfs, so this file is a bounded STAGING area and never storage — the tailer rotates it at the
/// cap rather than letting it eat RAM the OS and the daemons need. It is the ONLY source the
/// tailer writes to.
const LOG_FILE: &str = "/tmp/box.log";

/// The followed sources, `(LOG_SRC_* id, path)`, in the order they are polled.
///
/// Everything after the first entry is TAIL-ONLY. Those files could not simply be redirected into
/// `box.log`, because `session_supervisor.sh` and `projection_up.sh` PARSE them as IPC — the
/// pair-verify `grep`, the `tail -1` stall checks, and `bound_logs`' own reap list — so they keep
/// their own identity and lifecycle and the tailer never truncates them. `bound_logs` rewrites them
/// in place (`tail -c` into the same inode), which reads here as a shrink and restarts that source
/// at 0: the retained tail is re-sent, which is the right failure direction for a log.
const LOG_SOURCES: &[(u8, &str)] = &[
    (p::LOG_SRC_BOX, LOG_FILE),
    (p::LOG_SRC_AIRPLAYD, "/tmp/carplayd.log"),
    (p::LOG_SRC_AIRPLAYD_WL, "/tmp/carplayd_wl.log"),
    (p::LOG_SRC_IAP2D, "/tmp/iap2d.log"),
    (p::LOG_SRC_BT, "/tmp/bt.log"),
    (p::LOG_SRC_RADIO_AP_DHCP, "/tmp/radio_ap_dhcp.log"),
    (p::LOG_SRC_RADIO_BT_ATTACH, "/tmp/radio_bt_attach.log"),
    (p::LOG_SRC_CARPLAY_WIRELESS, "/tmp/wl.log"),
];

/// Bytes read per tick ACROSS ALL SOURCES. Bounds the work one dispatch pass can spend on logs, so
/// a daemon that just dumped a megabyte cannot stall A/V — the backlog drains over the next ticks.
const LOG_READ_CHUNK: usize = 8192;

/// Ceiling on everything the log path holds in RAM: encoded entries not yet framed, plus framed
/// bytes not yet written. Over it the OLDEST pending entries are dropped and counted, so a stalled
/// host turns a log stream into a reported gap rather than an OOM. Two orders below OUT_QUEUE_CAP:
/// diagnostics must never compete with the control plane for the box's memory.
const LOG_QUEUE_CAP: usize = 64 * 1024;

/// Tailer cadence while streaming — the same `Instant`-gated pattern as the `/tmp/bt_phase` mirror.
const LOG_TICK: Duration = Duration::from_millis(250);

/// Cadence of the cap check while NOT streaming: one `stat`, no reads. It still has to run, because
/// "disabled" is where the box spends most of its life and the file grows the whole time.
const LOG_IDLE_TICK: Duration = Duration::from_secs(2);

/// Poll timeout on a fully idle box (no host, no pending deadline). Was an indefinite block: every
/// box daemon appends to the tmpfs log whether or not a host is attached, so the cap has to be
/// enforced with nobody connected — which no inbound byte would ever wake us for. 0.5 Hz of a
/// `stat()` is far below the 2 Hz this loop already runs at while subscribed.
const LOG_IDLE_POLL_MS: libc::c_int = 2000;

/// One followed file. Only `LOG_SRC_BOX` is ever written to (rotated at the cap); the rest are
/// read-only tails owned by the supervisor.
struct LogSource {
    id: u8,
    path: &'static str,
    /// Held open across ticks while streaming. `O_NONBLOCK`, so no read here can park the dispatch
    /// loop; `O_RDWR` for the staged source only, because the cap `ftruncate`s this same fd.
    fd: Option<File>,
    /// Inode behind `fd`, so a file REPLACED under us (rather than truncated in place) is detected
    /// — otherwise the fd keeps the old inode alive and the source silently reads EOF forever.
    ino: u64,
    /// Offset up to which this file has been emitted. Streaming starts at 0 on enable.
    off: u64,
    /// File offset that already existed the moment this source was (re)opened at `off == 0`.
    /// Entries whose bytes fall at or before this offset are replayed history, not something
    /// that happened while the host was watching — see [`p::LOG_F_BACKFILL`]. 0 means "none": a
    /// source that was empty at open time, or has not been opened since the last reset.
    backfill_until: u64,
    /// Tail of a line with no `\n` yet, carried to the next tick. Capped at `LOG_MAX_LINE`.
    partial: Vec<u8>,
    /// Set once `partial` hit the cap and the rest of that line is being discarded, so the entry
    /// that eventually carries it is marked `LOG_F_TRUNCATED`.
    partial_clipped: bool,
    /// Lines of THIS source lost to [`LOG_QUEUE_CAP`] since its last `LOG_F_DROPPED` report.
    dropped: u32,
    /// Latched so a failing source reports ONCE per failure run, not once per tick. Per source, not
    /// global: several of these files legitimately never exist (carplayd_wl.log with no wireless session), and
    /// a shared latch that any other source's successful read cleared would print on every tick — into
    /// `box.log`, which is itself being tailed, so the error would feed itself lines to fail on.
    err_logged: bool,
}

impl LogSource {
    fn reset(&mut self) {
        self.fd = None;
        self.ino = 0;
        self.off = 0;
        self.backfill_until = 0;
        self.partial = Vec::new();
        self.partial_clipped = false;
        self.dropped = 0;
        self.err_logged = false;
    }
}

/// Tailer state for the CH_LOG stream. Grouped instead of spread across `Daemon`'s flat field list
/// because it is one self-contained machine whose `Default` IS the off state — which is also the
/// state a `CT_STOP` or a lost host must return it to.
struct LogTail {
    /// Armed by `CT_LOG_CTL`. Off by default; reset to off when the host goes away.
    enabled: bool,
    /// Rotation cap in bytes, applied to `LOG_SRC_BOX` only. 0 means "the host did not choose".
    cap: u64,
    srcs: Vec<LogSource>,
    /// Round-robin cursor: which source is polled first this tick, and which one gets this tick's
    /// single identity check. Advanced by one per tick so one chatty file cannot starve the others.
    rr: usize,
    /// Per-channel entry counter, incremented per entry and allowed to wrap. Advisory ordering
    /// only; deliberately NOT reset on re-enable, so a host can tell a re-arm from a gap.
    seq: u16,
    /// Drops attributed to the tailer itself (its own notes, or an entry with an unknown source).
    dropped_internal: u32,
    /// Encoded entries not yet packed into frames.
    pending: Vec<u8>,
    last_check: Option<Instant>,
}

impl Default for LogTail {
    fn default() -> Self {
        LogTail {
            enabled: false,
            cap: 0,
            srcs: LOG_SOURCES
                .iter()
                .map(|&(id, path)| LogSource {
                    id,
                    path,
                    fd: None,
                    ino: 0,
                    off: 0,
                    backfill_until: 0,
                    partial: Vec::new(),
                    partial_clipped: false,
                    dropped: 0,
                    err_logged: false,
                })
                .collect(),
            rr: 0,
            seq: 0,
            dropped_internal: 0,
            pending: Vec::new(),
            last_check: None,
        }
    }
}

impl LogTail {
    /// Log lines dropped at [`LOG_QUEUE_CAP`] and not yet reported to the host — per source plus the
    /// tailer's own. Each counter zeroes when its `LOG_F_DROPPED` report goes out, so this is the
    /// currently-unreported gap, not a lifetime total.
    fn dropped_pending(&self) -> u64 {
        self.srcs.iter().map(|s| s.dropped as u64).sum::<u64>() + self.dropped_internal as u64
    }

    /// The effective rotation cap: what the host asked for, or the protocol default when it sent 0.
    fn cap_bytes(&self) -> u64 {
        if self.cap == 0 {
            p::LOG_CAP_DEFAULT_KB as u64 * 1024
        } else {
            self.cap
        }
    }
}

/// Wall-clock milliseconds for an entry stamp. The box has no RTC battery, so this is bogus until
/// the host's `CT_SETTIME` lands; 0 on a clock before the epoch. Stamps are the host's problem to
/// interpret, never the box's to gate on.
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How many source lines a CH_LOG frame payload stands for, PER SOURCE. A drop report counts the
/// lines it reports, so re-dropping one folds its count forward instead of losing it.
fn count_log_entries(payload: &[u8]) -> Vec<(u8, u32)> {
    let mut per: Vec<(u8, u32)> = Vec::new();
    let mut off = 0;
    while let Some((e, used)) = p::decode_log_entry(&payload[off..]) {
        let n = e.dropped_count().unwrap_or(1);
        match per.iter_mut().find(|(s, _)| *s == e.source) {
            Some((_, c)) => *c = c.saturating_add(n),
            None => per.push((e.source, n)),
        }
        off += used;
    }
    per
}

/// Split `chunk` into complete lines, carrying an unterminated tail in `partial` for the next call
/// and invoking `emit(line, truncated)` per complete line.
///
/// `partial` is capped at `LOG_MAX_LINE` with the overflow discarded (`clipped`), because the carry
/// is the one buffer here a WRITER controls the size of: a daemon dumping a megabyte with no newline
/// would otherwise grow it without bound, which is exactly the RAM the cap exists to protect.
/// `start_off` is the file offset of `chunk[0]`, so `emit`'s third argument — the file offset
/// just past the newline that completed this line — lets the caller tell backfilled history from
/// bytes that landed in the file during this read (see `LogSource::backfill_until`).
fn split_log_lines(
    chunk: &[u8],
    start_off: u64,
    partial: &mut Vec<u8>,
    clipped: &mut bool,
    mut emit: impl FnMut(&[u8], bool, u64),
) {
    let mut consumed = 0u64;
    for piece in chunk.split_inclusive(|&b| b == b'\n') {
        consumed += piece.len() as u64;
        let complete = piece.last() == Some(&b'\n');
        let mut body = if complete { &piece[..piece.len() - 1] } else { piece };
        // Strip a CRLF's \r so it doesn't become a control character inside every entry.
        if complete && body.last() == Some(&b'\r') {
            body = &body[..body.len() - 1];
        }
        let room = p::LOG_MAX_LINE - partial.len();
        if body.len() > room {
            partial.extend_from_slice(&body[..room]);
            *clipped = true;
        } else {
            partial.extend_from_slice(body);
        }
        if complete {
            emit(partial, *clipped, start_off + consumed);
            partial.clear();
            *clipped = false;
        }
    }
}

/// Parse a write-time-stamped line: `@<unix_ms> <rest>` (ASCII digits then one space). Returns
/// the stamp and the remainder with the prefix stripped, or `None` if `line` does not open with
/// the convention — those lines keep the read-time stamp the tailer would otherwise apply.
fn parse_log_stamp(line: &[u8]) -> Option<(u64, &[u8])> {
    let rest = line.strip_prefix(b"@")?;
    let sp = rest.iter().position(|&b| b == b' ')?;
    let (digits, tail) = rest.split_at(sp);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let ms: u64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    Some((ms, &tail[1..]))
}

/// Connect to an `ip:port` target with a bounded deadline, then set the socket non-blocking so no
/// subsequent read/write on it can stall the single-threaded poll loop (#789/#834/#846). A blocking
/// connect to a dead/slow carplayd seam would otherwise wedge the whole
/// daemon (and its OCBM console) for the OS default connect timeout.
///
/// Literal addresses ONLY. `to_socket_addrs` on a hostname calls `getaddrinfo`, which has no
/// deadline of its own and would block this thread past `timeout` — the ceiling above bounds the
/// connect, not the resolve. Every target is one of carplayd's loopback seams.
fn connect_seam(target: &str, timeout: Duration) -> Option<TcpStream> {
    let addr = target.parse::<SocketAddr>().ok()?;
    let s = TcpStream::connect_timeout(&addr, timeout).ok()?;
    s.set_nonblocking(true).ok()?;
    Some(s)
}

/// One `pair_answer` request line for btd's control port, newline-terminated because
/// the server reads it with `read_line` and would otherwise block until its 5 s client timeout.
fn pair_answer_request(accept: bool) -> String {
    format!("{{\"cmd\":\"pair_answer\",\"accept\":{accept}}}\n")
}

/// `MGMT_PAIR_WINDOW` payload (`[seconds u16 LE]`) -> btd's `{"cmd":"pair_window",..}` line. None when the
/// payload is not exactly two bytes. btd clamps to 1..300 s (0 closes); clamped here as well, so the
/// line never carries a number btd would have to argue with.
fn pair_window_request(arg: &[u8]) -> Option<String> {
    let [lo, hi] = arg else {
        return None;
    };
    let secs = u16::from_le_bytes([*lo, *hi]).min(300);
    Some(format!("{{\"cmd\":\"pair_window\",\"seconds\":{secs}}}\n"))
}

/// Longest MGMT_SET_POLICY body relayed. A policy is a flag plus a handful of 17-char addresses;
/// anything near this is not a policy, and btd reads one line into memory.
const POLICY_BODY_MAX: usize = 4096;

/// `MGMT_SET_POLICY` body (`{"autoConnect":..,"order":[..]}`) -> btd's `{"cmd":"policy",..}` line.
/// None when the body is not one JSON object on one line: btd validates the fields (fail-closed),
/// this only guarantees the framing — a newline inside would split it into two requests.
fn policy_request(body: &str) -> Option<String> {
    let body = body.trim();
    if body.len() > POLICY_BODY_MAX || !body.starts_with('{') || !body.ends_with('}') || body.contains(['\n', '\r']) {
        return None;
    }
    let rest = body[1..].trim_start();
    Some(if rest.starts_with('}') {
        "{\"cmd\":\"policy\"}\n".to_string()
    } else {
        format!("{{\"cmd\":\"policy\",{rest}\n")
    })
}

/// `MGMT_CONNECT_DEVICE` body (a MAC, or empty) -> btd's `{"cmd":"connect"..}` line. None for anything
/// that is not `AA:BB:CC:DD:EE:FF` hex, so nothing but an address reaches the JSON.
fn connect_request(mac: &str) -> Option<String> {
    let mac = mac.trim();
    if mac.is_empty() {
        return Some("{\"cmd\":\"connect\"}\n".to_string());
    }
    is_mac(mac).then(|| format!("{{\"cmd\":\"connect\",\"address\":\"{mac}\"}}\n"))
}

/// `MGMT_SWITCH_DEVICE` body (a MAC) -> btd's `{"cmd":"switch"..}` line. The address is required:
/// unlike a connect, a switch naming no phone would end a session for no one. None for anything else.
fn switch_request(mac: &str) -> Option<String> {
    let mac = mac.trim();
    is_mac(mac).then(|| format!("{{\"cmd\":\"switch\",\"address\":\"{mac}\"}}\n"))
}

/// `AA:BB:CC:DD:EE:FF` hex, so nothing but an address reaches btd's JSON.
fn is_mac(mac: &str) -> bool {
    mac.len() == 17
        && mac.split(':').count() == 6
        && mac.split(':').all(|o| o.len() == 2 && o.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// One request/response round trip with btd's control port, bounded at every step (connect, write
/// and read are each capped at 250 ms) because this runs on the dispatch thread that also carries the
/// host heartbeats. True when btd answered `"ok":true`.
fn btd_round_trip(line: &str) -> bool {
    btd_reply(line).is_some_and(|reply| reply.contains("\"ok\":true"))
}

/// [`btd_round_trip`]'s exchange, returning btd's reply line; None when btd could not be asked.
fn btd_reply(line: &str) -> Option<String> {
    let Some(mut s) = connect_seam(WIRELESS_CONTROL_ADDR, Duration::from_millis(250)) else {
        eprintln!("[ocbmd] device policy: btd control port {WIRELESS_CONTROL_ADDR} unreachable");
        return None;
    };
    let _ = s.set_nonblocking(false);
    let _ = s.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
    if let Err(e) = s.write_all(line.as_bytes()) {
        eprintln!("[ocbmd] device policy: write to btd failed: {e}");
        return None;
    }
    let mut buf = [0u8; 512];
    let mut got = Vec::new();
    while !got.contains(&b'\n') && got.len() < buf.len() {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => {
                eprintln!("[ocbmd] device policy: no answer from btd: {e}");
                return None;
            }
        }
    }
    let reply = String::from_utf8_lossy(&got).trim().to_string();
    eprintln!("[ocbmd] device policy: btd -> {reply}");
    Some(reply)
}

/// btd's live wireless session: whether one is live and its phone (`AA:BB:..`, empty when unknown).
/// None when btd could not be asked.
fn btd_session() -> Option<(bool, String)> {
    let reply = btd_reply("{\"cmd\":\"status\"}\n")?;
    let active = reply.contains("\"active\":true");
    let address = reply
        .split("\"address\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or("")
        .to_string();
    Some((active, address))
}

/// Set while a forget waits for no session to be live: its AirPlay pairings clear and btd restarts then.
const FORGET_PENDING_FLAG: &str = "/tmp/ocbm_forget_pending";

/// How a forget goes, given btd's live session ([`btd_session`]) and the phone forgotten.
#[derive(Debug, PartialEq, Eq)]
enum ForgetWay {
    /// No session live, the forgotten phone's own, one btd can't name, or btd not answering: the bond,
    /// every AirPlay pairing and a wireless restart, as before.
    Now,
    /// Another phone's session is live: btd drops the bond in place; the pairings and the restart wait.
    KeepLive,
}

fn forget_way(
    session: Option<(bool, String)>,
    mac: &str,
) -> ForgetWay {
    match session {
        Some((true, live)) if !live.is_empty() && !live.eq_ignore_ascii_case(mac) => ForgetWay::KeepLive,
        _ => ForgetWay::Now,
    }
}

/// MGMT_FORGET_DEVICE. Forgetting the idle phone used to end the live phone's session and clear its
/// AirPlay pairing too (2026-11-01 bench: a btd restart, and both phones redid pair-setup). Now, with
/// another phone's session live, btd drops the bond in place (no restart: the forgotten phone is no
/// longer paged and is refused the Wi-Fi details), and [`forget_pending_tick`] clears the AirPlay
/// pairings and restarts btd once no session is live. The pairings still go all at once: the store is
/// keyed by each phone's AirPlay pairing identity, not its address (see [`forget_airplay_peers`]).
fn forget_device(mac: &str) -> bool {
    let way = forget_way(btd_session(), mac);
    eprintln!("[ocbmd] mgmt: forget {mac}: {way:?}");
    match way {
        ForgetWay::KeepLive => {
            let Some(line) = forget_request(mac) else {
                return false;
            };
            let ok = btd_round_trip(&line);
            let _ = std::fs::write(FORGET_PENDING_FLAG, "1");
            ok
        }
        ForgetWay::Now => {
            let ok = forget_one_bond(mac);
            forget_airplay_peers();
            request_wireless_restart();
            let _ = std::fs::remove_file(FORGET_PENDING_FLAG);
            ok
        }
    }
}

/// btd's `{"cmd":"forget"}` line for an `AA:BB:CC:DD:EE:FF` address; None for anything else.
fn forget_request(mac: &str) -> Option<String> {
    let mac = mac.trim();
    is_mac(mac).then(|| format!("{{\"cmd\":\"forget\",\"address\":\"{mac}\"}}\n"))
}

/// The cross-process host-presence flag carplayd read to gate the session (docs/carplay/02_SESSION_LIFECYCLE.md).
///
/// The `cfg(test)` alias is not cosmetic: the presence/teardown tests really write and delete these
/// three files, and under the real names a `cargo test` on the box would tear down a live session.
#[cfg(not(test))]
const HOST_PRESENT_FLAG: &str = "/tmp/host_present";
#[cfg(test)]
const HOST_PRESENT_FLAG: &str = "/tmp/ocbmd_selftest_host_present";

/// The uptime at which [`HOST_PRESENT_FLAG`] last went to 1: the connect timeline's origin
/// (`box_common::timeline::ORIGIN`). The flag's own mtime is on the wall clock, which the host sets mid-session.
/// `cfg(test)` for the reason [`HOST_PRESENT_FLAG`] has it.
#[cfg(not(test))]
const HOST_PRESENT_UPTIME: &str = box_common::timeline::ORIGIN;
#[cfg(test)]
const HOST_PRESENT_UPTIME: &str = "/tmp/ocbmd_selftest_host_present_uptime";

/// The uptime (seconds) when a host's first HELLO arrived, and when it first sent anything after it
/// ([`Daemon::note_host_frame`]). The one-file install's dispatcher sends a trial back to stock when the
/// first has been there two minutes without the second: an ocbmd that hears the host and never
/// answers it (the truck adapter, 2 Nov, before [`AccIo::Direct`]). `cfg(test)` names for the reason
/// [`HOST_PRESENT_FLAG`] has them.
#[cfg(not(test))]
const HEARD_FILE: &str = "/tmp/ocbmd_heard";
#[cfg(test)]
const HEARD_FILE: &str = "/tmp/ocbmd_selftest_heard";
#[cfg(not(test))]
const ANSWERED_FILE: &str = "/tmp/ocbmd_answered";
#[cfg(test)]
const ANSWERED_FILE: &str = "/tmp/ocbmd_selftest_answered";

/// The session supervisor's pid (its singleton lock). `cfg(test)`: nothing to signal.
#[cfg(not(test))]
const SUPERVISOR_PID_FILE: &str = "/tmp/.sup_lock/pid";
#[cfg(test)]
const SUPERVISOR_PID_FILE: &str = "/tmp/ocbmd_selftest_no_such_sup_pid";

/// Cut the supervisor's 1 s tick short when a host arrives (SIGUSR1, which it traps): about 0.5 s of every connect on
/// average (the Mac's 13 Nov brief, item 1). Only a process whose command line names session_supervisor gets it: a
/// recycled pid must never take a signal whose default action ends it.
fn wake_supervisor(pid_file: &str) {
    let Some(pid) = std::fs::read_to_string(pid_file).ok().and_then(|s| s.trim().parse::<libc::pid_t>().ok()) else {
        return;
    };
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    if pid > 0 && String::from_utf8_lossy(&cmdline).contains("session_supervisor") {
        // SAFETY: a signal to the supervisor just identified; it traps USR1.
        unsafe { libc::kill(pid, libc::SIGUSR1) };
    }
}

/// A host silent this long, then speaking again, gets a log line ([`Daemon::handle`]).
const HOST_SILENCE: Duration = Duration::from_secs(5);

/// The system uptime as /proc/uptime gives it (seconds, two decimals), for log lines.
fn uptime_text() -> String {
    std::fs::read_to_string("/proc/uptime").unwrap_or_default().split(' ').next().unwrap_or("?").trim().to_string()
}

/// Write the system uptime, in whole seconds, to `path` (the clock is set by the host and jumps; the
/// uptime does not).
fn write_uptime_file(path: &str) {
    let up = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    let secs = up.split(['.', ' ']).next().unwrap_or("0");
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, format!("{secs}\n")).and_then(|_| std::fs::rename(&tmp, path)).is_err() {
        eprintln!("[ocbmd] could not write {path}");
    }
}

/// Whether an ocbmd earlier this boot heard a host's HELLO ([`HEARD_FILE`]) and had the host's next
/// frame ([`ANSWERED_FILE`]): a restart carries on from them. The truck adapter, 2 Nov 21:06: the ocbmd
/// that heard the HELLO restarted for [`AccIo::Direct`], its queued HELLO_ACK went out as it exited, and
/// the host's SUBSCRIBE came to the new ocbmd. That one had seen no HELLO, so it never counted the
/// answer, and the dispatcher sent a working trial back to stock two minutes later.
fn host_frames_on_record() -> (bool, bool) {
    (std::path::Path::new(HEARD_FILE).exists(), std::path::Path::new(ANSWERED_FILE).exists())
}

/// Whether `/tmp/phone_identity` (text `now`, written at `written`) goes to the host, which was last sent
/// `sent` (written at `sent_written`); `sent` None = a fresh host, which is always told. New text goes, and
/// so does the same text rewritten: carplayd rewrites the file at each session's SETUP, so a rewrite is a
/// new session even for the same phone. An empty file is not a session.
fn phone_ident_due(
    now: &str,
    written: Option<std::time::SystemTime>,
    sent: Option<&str>,
    sent_written: Option<std::time::SystemTime>,
) -> bool {
    let rewritten = !now.is_empty() && written.is_some() && written != sent_written;
    Some(now) != sent || (rewritten && sent.is_some())
}

/// The wireless SSP Numeric-Comparison code the ssp_agent publishes during pairing (absent = none).
const PAIRING_CODE_FILE: &str = "/tmp/pairing_code";
/// btd's loopback JSON control port (`control::CONTROL_PORT`), where the host's
/// `CT_PAIR_CONFIRM` answer is delivered as `{"cmd":"pair_answer","accept":…}`. Loopback literal —
/// `connect_seam` refuses anything it would have to resolve.
///
/// The `cfg(test)` port is not cosmetic (same reasoning as `HOST_PRESENT_FLAG`): the forwarding test
/// binds a listener and asserts the bytes, and on the real port a `cargo test` run on the box would
/// answer a LIVE pairing prompt.
#[cfg(not(test))]
const WIRELESS_CONTROL_ADDR: &str = "127.0.0.1:9115";
#[cfg(test)]
const WIRELESS_CONTROL_ADDR: &str = "127.0.0.1:19115";
/// Present while btd's pairing window is open (`ssp_agent::PAIR_WINDOW_FLAG`); mirrored as `BH_PAIR_WINDOW`.
const PAIR_WINDOW_FILE: &str = "/tmp/bt_pair_window";
/// Written by `wireless::bt_driver::publish_bt_phase` on every iAP2 handshake transition.
const BT_PHASE_FILE: &str = "/tmp/bt_phase";

/// Phone-on-bus flag written (atomically) by session_supervisor.sh while a host is present; ocbmd
/// mirrors transitions to the host as SEV_PHONE_PRESENT/ABSENT (truthful "waiting for phone").
const PHONE_PRESENT_FLAG: &str = "/tmp/phone_present";

/// Ephemeral landing spot for the host-pushed `VehicleConfig` YAML (task #5 / docs/carplay/04_CAPABILITIES_AND_CONFIG.md). carplayd reads
/// this per control connection to build `/info`. It is written on SUBSCRIBE and removed on STOP /
/// heartbeat-loss / startup, so a config NEVER outlives its session (host-authoritative / ephemeral).
#[cfg(not(test))]
const CARPLAY_CFG_FILE: &str = "/tmp/carplay_cfg.yaml";
#[cfg(test)]
const CARPLAY_CFG_FILE: &str = "/tmp/ocbmd_selftest_cfg.yaml";

// --- CH_MGMT ("CCPA" tab) helpers. Dependency-free by design: direct /sys+/proc reads, no serde_json. ---
/// Persistent BR/EDR bond store (mirrors ssp_agent's `LINK_KEY_STORE`); 25-byte records, bdaddr first.
const BT_LINK_KEY_STORE: &str = "/etc/carplay/bt_link_keys";
/// Flag the supervisor watches to bounce btd (restart-wireless / forget-device reload).
const WIRELESS_RESTART_FLAG: &str = "/tmp/wireless_restart";
// App-commanded radio inhibit (docs/carplay/04_CAPABILITIES_AND_CONFIG.md radio gating): present = radios must be OFF now.
// Written/cleared ONLY from host CT_RADIO commands and the session lifecycle below (go_idle /
// fresh SUBSCRIBE / daemon startup) — this is an app-commanded surface, not an on-box lever.
// The supervisor polls it at 1 Hz alongside /tmp/host_present.
#[cfg(not(test))]
const RADIO_OFF_FLAG: &str = "/tmp/radio_off";
#[cfg(test)]
const RADIO_OFF_FLAG: &str = "/tmp/ocbmd_selftest_radio_off";

/// Read a file and trim it, or "" on any error (for the info snapshot's small /sys+/proc reads).
fn read_trim(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Does a process whose `comm` and argv[0] basename are as given answer to `name`?
///
/// Split out of [`running_procs`] so the truncation rule is testable without a /proc to read:
/// the kernel caps `comm` at TASK_COMM_LEN-1 = 15 bytes, and two of the names this box asks
/// about are longer than that ("btd" is 16), so a naive `comm == name` misses
/// exactly the daemon whose health bit matters most.
fn proc_name_matches(comm: &str, argv0_base: &str, name: &str) -> bool {
    let trunc = if name.len() > 15 { &name[..15] } else { name };
    comm == name || comm == trunc || argv0_base == name
}

/// Which of `names` are running — one scan of /proc (no `pgrep` spawn), matching the kernel's
/// `comm` and the basename of argv[0].
///
/// NOT `/proc/<pid>/exe`. That readlink resolves to the real file on disk, so any layout where the
/// name a daemon is invoked as differs from the file it executes — a busybox-style multicall image
/// behind `/usr/sbin/<name>` symlinks, or a rename — silently reports every daemon absent. That
/// would dark `CT_BOX_HEALTH`'s BH_IAP2D/BH_AIRPLAYD/BH_CARPLAY_WIRELESS bits and `MGMT_INFO`'s
/// process list while projection worked perfectly, which is the worst shape of a health bug: the
/// host app believes the box is dead and the box believes it is fine. `comm` and argv[0] both
/// follow the invoked path, so they survive that; this is also what every `pgrep`/`pkill` pattern
/// in session_supervisor.sh matches on, so ocbmd and the supervisor now agree by construction.
///
/// `comm` is truncated by the kernel to TASK_COMM_LEN-1 = 15 bytes, so "btd" (16)
/// arrives as "carplay-wireles" — match the truncation explicitly rather than missing it.
fn running_procs(names: &[&str]) -> Vec<bool> {
    let mut found = vec![false; names.len()];
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for ent in rd.flatten() {
            let dir = ent.path();
            let comm = std::fs::read_to_string(dir.join("comm"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let argv0_base = std::fs::read(dir.join("cmdline"))
                .ok()
                .and_then(|b| {
                    let first = b.split(|&c| c == 0).next()?.to_vec();
                    let s = String::from_utf8_lossy(&first).into_owned();
                    s.rsplit('/').next().map(|x| x.to_string())
                })
                .unwrap_or_default();
            if comm.is_empty() && argv0_base.is_empty() {
                continue;
            }
            for (i, n) in names.iter().enumerate() {
                if proc_name_matches(&comm, &argv0_base, n) {
                    found[i] = true;
                }
            }
        }
    }
    found
}

/// Rootfs `/` (total_kb, free_kb) via statvfs (no `df` spawn).
fn rootfs_stats_kb() -> (u64, u64) {
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c"/".as_ptr(), &mut s) == 0 {
            let frsize = s.f_frsize as u64;
            return (
                s.f_blocks as u64 * frsize / 1024,
                s.f_bfree as u64 * frsize / 1024,
            );
        }
    }
    (0, 0)
}

/// Is Simple Pairing mode on? No /sys mirror exists, so parse `hciconfig hci0 sspmode` (one spawn).
///
/// Reads stdout to EOF rather than using `.output()`, and deliberately never waits. `main()` sets
/// `SIGCHLD = SIG_IGN` so the CONSOLE root shell auto-reaps; under that disposition Linux reaps every
/// child itself and `waitpid()` returns ECHILD. `.output()` waits, so it returned `Err` on every call
/// and `.unwrap_or(false)` reported SSP disabled on boxes where `hciconfig hci0 sspmode` says Enabled
/// — MGMT_GET_INFO's box-info was wrong for the whole life of that code. This is the same ECHILD trap
/// `wireless/src/av.rs:150` documents (#63) and avoids there by double-forking instead of ignoring
/// SIGCHLD. Fixed 2026-07-29. Nothing here needs the exit status; EOF on the pipe means the child is
/// gone either way, and SIG_IGN guarantees it leaves no zombie.
fn ssp_enabled() -> bool {
    child_stdout("hciconfig", &["hci0", "sspmode"], Duration::from_secs(2))
        .is_some_and(|out| String::from_utf8_lossy(&out).contains("Enabled"))
}

/// What `cmd args` writes to stdout, read to EOF within `limit`; None when it can't be started, times out
/// or fails. Bounded read (was read_to_string to EOF with no deadline — a wedged hciconfig froze the
/// whole daemon). Still deliberately NO waitpid anywhere: SIGCHLD is SIG_IGN so waitpid() returns
/// ECHILD and the kernel auto-reaps; a killed or exited child leaves no zombie either way. Poll the
/// pipe against the deadline; on timeout or a hard error, kill the child — EOF on the pipe still means
/// the child is gone.
fn child_stdout(cmd: &str, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let mut child = std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let pipe = child.stdout.take()?;
    let fd = pipe.as_raw_fd();
    let deadline = Instant::now() + limit;
    let mut out: Vec<u8> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            return None;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = remaining.as_millis().max(1) as libc::c_int;
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r == 0 {
            let _ = child.kill(); // timed out — don't let one sample stall the probe thread
            return None;
        }
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue; // EINTR — retry with the remaining budget
            }
            let _ = child.kill();
            return None;
        }
        let mut tmp = [0u8; 128];
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr() as *mut libc::c_void, tmp.len()) };
        if n == 0 {
            break; // EOF: the child is gone (SIG_IGN guarantees it leaves no zombie)
        } else if n > 0 {
            out.extend_from_slice(&tmp[..n as usize]);
        } else {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            let _ = child.kill();
            return None;
        }
    }
    drop(pipe);
    Some(out)
}

/// `ssp_enabled()` behind a short-TTL cache. Every SSP sample is host-REQUESTED — SUBSCRIBE and
/// MGMT_GET_INFO (the app polling the CCPA tab) both set [`BtProbe::request_ssp`] — so an app sitting
/// on that tab would otherwise fork `hciconfig` every 2 s for the life of the session. SSP mode is set
/// once at Bluetooth bring-up and effectively never changes at runtime, so a 30 s TTL bounds the spawn
/// to at most once per 30 s while still picking up a wireless restart within that window (audit Fix #4).
/// Monotonic `Instant` (not the box's arbitrary RTC) drives the TTL. The `bt_probe` thread is the only
/// caller (it was the dispatch loop, which is the hang this moved off it), so holding the mutex across
/// the spawn is uncontended; if a second caller is ever added, compute `ssp_enabled()` outside the lock.
fn ssp_enabled_cached() -> bool {
    static CACHE: std::sync::Mutex<Option<(bool, Instant)>> = std::sync::Mutex::new(None);
    const TTL: Duration = Duration::from_secs(30);
    let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((v, t)) = *g {
        if t.elapsed() < TTL {
            return v;
        }
    }
    let v = ssp_enabled();
    *g = Some((v, Instant::now()));
    v
}

/// Is `hci0` present AND powered up?
///
/// `HCIGETDEVINFO` on a raw HCI socket — the same ioctl `hciconfig` uses to print `UP RUNNING`.
///
/// # Why not sysfs
///
/// The obvious test, `Path::exists("/sys/class/bluetooth/hci0")`, is what this replaced, and it is
/// too weak: the node is created when the controller is REGISTERED and survives `hciconfig hci0
/// down`, which `wireless_down` does deliberately (it leaves the module attached because re-attach
/// is the flaky part). So it could not distinguish a healthy idle radio from one powered down
/// mid-session — both read as "present".
///
/// The next obvious thing, reading `hci0/flags`, DOES NOT WORK HERE and was tried: on this box's
/// 3.14 kernel the node exposes only `address device name power subsystem type uevent`. There is no
/// `flags`, so that read fails and reports "no controller" against an `hci0` that is UP RUNNING —
/// strictly worse than the sysfs-exists test. Verified on hardware 2026-08-29; do not reintroduce it.
///
/// # Cost — and why this MUST NOT run on the dispatch loop
///
/// One `socket()` + one `ioctl()` + one `close()`, no fork. That reads as non-blocking and it is,
/// against a healthy controller. It is NOT against a controller being torn down: `HCIGETDEVINFO`
/// takes the HCI device locks, and while `hci_unregister_dev` holds them the ioctl parks in an
/// UNINTERRUPTIBLE wait on this 3.14 kernel — unkillable, unbounded. Reproduced on the bench while
/// `radio_hal.sh` was recovering a wedged controller (`kill -9 rtk_hciattach`, line discipline
/// closed, `hci0` unregistering): ocbmd stopped reading `/dev/usb_accessory` mid-ioctl and stayed
/// that way for >5 minutes — no HELLO_ACK, no exit, so no respawn — until a power cycle.
///
/// So this is called from ONE place only: the [`BtProbe`] thread. The dispatch loop reads its
/// atomics. Do not "simplify" it back onto the tick.
///
/// A false result covers the case that actually bit us: no controller registered at all, which is
/// what a missing `hci_uart` module produces while every layer above still reports success
/// (`docs/ops/06_CORRECTIONS_LEDGER.md` R-20W-5).
fn hci0_up() -> bool {
    // linux/bluetooth: AF_BLUETOOTH=31, BTPROTO_HCI=1. HCIGETDEVINFO = _IOR('H', 211, int).
    const AF_BLUETOOTH: libc::c_int = 31;
    const BTPROTO_HCI: libc::c_int = 1;
    const HCIGETDEVINFO: libc::c_ulong = 0x8004_48D3;
    const HCI_UP: u32 = 1 << 0;

    // `hci_dev_info`'s prefix, which is all we read: dev_id, name[8], bdaddr[6], flags. The kernel
    // writes the whole struct, so the buffer must be large enough for ALL of it — hence the padding
    // rather than a 4-field struct the ioctl would write past.
    #[repr(C)]
    struct HciDevInfo {
        dev_id: u16,
        name: [u8; 8],
        bdaddr: [u8; 6],
        flags: u32,
        _rest: [u8; 200], // features/pkt_type/mtus/stats; generous, never read
    }

    unsafe {
        let fd = libc::socket(AF_BLUETOOTH, libc::SOCK_RAW, BTPROTO_HCI);
        if fd < 0 {
            return false;
        }
        let mut di: HciDevInfo = std::mem::zeroed();
        di.dev_id = 0; // hci0
        let rc = libc::ioctl(fd, HCIGETDEVINFO as _, &mut di as *mut HciDevInfo);
        libc::close(fd);
        rc >= 0 && (di.flags & HCI_UP) != 0
    }
}

/// Milliseconds on a process-wide monotonic clock.
///
/// The `bt_probe` thread stamps a sample and the dispatch loop ages it, so the two need a shared
/// clock — and an `Instant` cannot live in an atomic. Both sides reduce it to a `u64` against one
/// lazily-fixed base. `+ 1` so a sample taken in the first millisecond of the process still stamps
/// non-zero: 0 is reserved for "the probe has never published", which is permanently stale.
fn mono_ms() -> u64 {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

const BT_HCI_UP: u32 = 1 << 0;
const BT_SSP: u32 = 1 << 1;
/// SSP has been sampled at least once. Distinguishes "SSP is off" from "not asked yet", which the
/// old `Option<bool>` carried and a bare bit would lose.
const BT_SSP_VALID: u32 = 1 << 2;

/// How long a [`BtProbe`] sample may be trusted. Comfortably over the 2 s sample cadence plus the
/// 2 s bounded `hciconfig` read that can share a pass, so a healthy probe never trips it; short
/// enough that a probe wedged in the kernel becomes visible to the host inside one health mirror.
const BT_SAMPLE_MAX_AGE_MS: u64 = 10_000;

fn bt_pack(hci_up: bool, ssp: bool, ssp_valid: bool) -> u32 {
    (if hci_up { BT_HCI_UP } else { 0 })
        | (if ssp { BT_SSP } else { 0 })
        | (if ssp_valid { BT_SSP_VALID } else { 0 })
}

fn bt_unpack(v: u32) -> (bool, bool, bool) {
    (v & BT_HCI_UP != 0, v & BT_SSP != 0, v & BT_SSP_VALID != 0)
}

/// Is a sample stamped at `stamp_ms` still usable at `now_ms`? `stamp_ms == 0` = never published.
fn bt_sample_fresh(now_ms: u64, stamp_ms: u64) -> bool {
    stamp_ms != 0 && now_ms.saturating_sub(stamp_ms) <= BT_SAMPLE_MAX_AGE_MS
}

/// Every Bluetooth probe ocbmd performs, moved off the dispatch loop onto one long-lived thread.
///
/// `hci0_up()` (see its "why this MUST NOT run on the dispatch loop") and `ssp_enabled()` (which
/// forks `hciconfig`) are the only two, and both can park for an unbounded time while the radio
/// seam is recovering a controller. They ran inline on ocbmd's single-threaded `poll()` loop, so
/// one of them blocking stopped USB reads, the heartbeat, the MFi relay and A/V — the box went
/// silent with no exit, hence no respawn.
///
/// The thread samples on its OWN clock and publishes into these atomics; the dispatch loop only
/// ever loads them. If the thread never returns from the kernel the process keeps serving USB and
/// the samples simply go stale, which reads as UNKNOWN (see [`BtProbe::snapshot`]).
///
/// The thread is deliberately never joined on any exit path — it may never be joinable.
/// `std::process::exit` tears it down.
struct BtProbe {
    /// `BT_*` bits from the last published sample.
    state: std::sync::atomic::AtomicU32,
    /// [`mono_ms`] at that sample. 0 = none yet.
    stamp_ms: std::sync::atomic::AtomicU64,
    /// Set by the dispatch loop (SUBSCRIBE, MGMT_GET_INFO), consumed by the thread: sample SSP once.
    ssp_req: std::sync::atomic::AtomicBool,
}

impl BtProbe {
    fn new() -> Self {
        BtProbe {
            state: std::sync::atomic::AtomicU32::new(0),
            stamp_ms: std::sync::atomic::AtomicU64::new(0),
            ssp_req: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Publish one sample: state first, stamp last with `Release`, so a reader that sees a fresh
    /// stamp is guaranteed to see the state that belongs to it.
    fn publish(&self, hci_up: bool, ssp: bool, ssp_valid: bool) {
        use std::sync::atomic::Ordering;
        self.state
            .store(bt_pack(hci_up, ssp, ssp_valid), Ordering::Relaxed);
        self.stamp_ms.store(mono_ms(), Ordering::Release);
    }

    /// `(hci_up, ssp, fresh)`. A stale sample — a wedged or never-started probe thread — reports
    /// both bits false rather than the last value it happened to have: "we do not know" must not
    /// look like "the controller is up", because the host acts on `BH_HCI_PRESENT`.
    fn snapshot(&self) -> (bool, bool, bool) {
        use std::sync::atomic::Ordering;
        let stamp = self.stamp_ms.load(Ordering::Acquire);
        let (hci_up, ssp, ssp_valid) = bt_unpack(self.state.load(Ordering::Relaxed));
        let fresh = bt_sample_fresh(mono_ms(), stamp);
        (fresh && hci_up, fresh && ssp && ssp_valid, fresh)
    }

    /// Ask for a fresh SSP sample (once per session, at SUBSCRIBE; also on MGMT_GET_INFO, which the
    /// app can send with no subscription behind it). Fire-and-forget: it lands within one pass.
    fn request_ssp(&self) {
        self.ssp_req
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Start the `bt_probe` thread and hand back the handle the dispatch loop reads.
///
/// If the spawn itself fails the samples stay at "never published", i.e. permanently stale, which
/// the health mirror and the `probe_stale=1` health line both report — a degraded box, not a wedged
/// one.
fn bt_probe_start() -> std::sync::Arc<BtProbe> {
    let probe = std::sync::Arc::new(BtProbe::new());
    let t = std::sync::Arc::clone(&probe);
    let spawned = std::thread::Builder::new()
        .name("bt_probe".to_string())
        .spawn(move || {
            // SSP is latched across passes: it is set once at BT bring-up and does not change after
            // it, so it is re-read only when the dispatch loop asks.
            let mut ssp = false;
            let mut ssp_valid = false;
            loop {
                let hci_up = hci0_up();
                t.publish(hci_up, ssp, ssp_valid);
                if t.ssp_req.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    // Published separately, and AFTER the hci sample: this one can take up to 2 s
                    // (bounded pipe read), and the hci bit must not be held back behind it.
                    ssp = ssp_enabled_cached();
                    ssp_valid = true;
                    t.publish(hci_up, ssp, ssp_valid);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    if let Err(e) = spawned {
        eprintln!("[ocbmd] bt_probe thread failed to start ({e}) — BT health will read UNKNOWN");
    }
    probe
}

/// Envelope flags for one state-mirror frame: a complete single-frame message, plus `F_REPLAY` when
/// the mirror had no prior value (a fresh `CT_SUBSCRIBE`, or the first read after an `ocbmd` restart)
/// and is therefore telling the host something it may already know rather than reporting a change.
/// `is_none()` — not a "did the host just resubscribe" marker — is the predicate deliberately: the
/// restart case is also a None->Some transition and a resubscribe marker would miss it (audit 3.5).
fn mirror_flags(replay: bool) -> u8 {
    if replay {
        p::F_SOM | p::F_EOM | p::F_REPLAY
    } else {
        p::F_SOM | p::F_EOM
    }
}

/// The advertised accessory name derived like `iap2-core::accessory_name`, which `btd` gives Bluetooth:
/// `CarLink-<last-4-hex>` of the Wi-Fi MAC, else the serial; `CarLink` if neither is readable. (Not the
/// SSID's suffix on every unit: the radio seam names the AP from the first wireless interface, which on
/// the dev adapter is `sta0`, where `wlan0` gives this name.)
fn bt_name_from(wifi_mac: &str, serial: &str) -> String {
    let sfx = |s: &str| -> Option<String> {
        let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        (hex.len() >= 4).then(|| hex[hex.len() - 4..].to_ascii_lowercase())
    };
    match sfx(wifi_mac).or_else(|| sfx(serial)) {
        Some(s) => format!("CarLink-{s}"),
        None => "CarLink".to_string(),
    }
}

/// The one-file installer's record of this adapter's radio addresses, read from stock before the
/// install changed anything (`ccpa/installer/once.sh`): `wlan0=<MAC>` and `hci0=<MAC>`, one per line.
/// A box converted the older way has none. The `cfg(test)` path because a test writes it.
#[cfg(not(test))]
const INSTALL_ADDRESSES: &str = "/etc/ocbm/addresses.txt";
#[cfg(test)]
const INSTALL_ADDRESSES: &str = "/tmp/ocbmd_selftest_addresses.txt";

/// The Wi-Fi MAC the adapter's name comes from: `wlan0`'s (`live`), which exists only once the radios
/// are up, else the `wlan0=` line of the installer's record (`addresses`). The app asks at SUBSCRIBE,
/// before the radios are up, so from the live address alone its pairing screen said CarLink-0264, the
/// serial's suffix, while the iPhone listed `btd`'s CarLink-fd6c (the dev adapter, 31 Oct).
fn name_wifi_mac(live: &str, addresses: &str) -> String {
    if !live.is_empty() {
        return live.to_string();
    }
    addresses
        .lines()
        .find_map(|l| l.trim().strip_prefix("wlan0="))
        .map_or_else(String::new, |m| m.trim().to_string())
}

/// Bonded BR/EDR devices as uppercase MAC strings. The 25-byte record's bdaddr is little-endian, so it
/// is reversed for display (and to match `forget_one_bond`'s comparison).
fn bonded_macs() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(b) = std::fs::read(BT_LINK_KEY_STORE) {
        for r in b.as_chunks::<25>().0 {
            out.push(format!(
                "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                r[5], r[4], r[3], r[2], r[1], r[0]
            ));
        }
    }
    out
}

/// Remove the bond record for `mac` (display form), atomically rewriting the store. True if the file was
/// read + rewritten (whether or not the mac was present — an absent mac is a no-op success).
fn forget_one_bond(mac: &str) -> bool {
    let want = mac.to_ascii_uppercase();
    let b = match std::fs::read(BT_LINK_KEY_STORE) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let mut out = Vec::new();
    for r in b.as_chunks::<25>().0 {
        let m = format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            r[5], r[4], r[3], r[2], r[1], r[0]
        );
        if m != want {
            out.extend_from_slice(r);
        }
    }
    let tmp = format!("{BT_LINK_KEY_STORE}.tmp");
    std::fs::write(&tmp, &out)
        .and_then(|_| std::fs::rename(&tmp, BT_LINK_KEY_STORE))
        .is_ok()
}

/// Where carplayd persists AirPlay pairings — `[u8 id_len][id][32 B LTPK]` repeated.
const PEER_STORE: &str = "/etc/carplay_peers.bin";

/// Drop every stored AirPlay pairing, so a forgotten phone genuinely re-pairs from scratch.
///
/// Forgetting the BR/EDR bond alone is NOT a fresh pairing: the phone must redo Bluetooth SSP, but
/// its AirPlay long-term key survives here and the next session takes the fast pair-verify path. The
/// box would go on holding a 32-byte key for a device the user asked it to forget.
///
/// **Why the WHOLE store and not just that phone.** The peer store is keyed by the controller's
/// AirPlay pairing identity — the `IDENTIFIER` TLV from pair-setup M5 (`pairing/src/setup.rs:199`)
/// — not by its BR/EDR MAC, and that id never leaves the pairing crate (it is local to
/// `verify.rs:162`). Nothing on the box can answer "which LTPK belongs to this MAC", so a
/// per-device removal would need a MAC->pairing-id map recorded at SETUP. Chosen trade (owner
/// decision, 2026-08-16): clear all. The collateral cost is that OTHER bonded phones redo
/// pair-setup on their next connect — the slow path, not a prompt, since pair-setup is
/// MFi-authenticated and automatic. A slightly longer reconnect once, and nothing the user sees.
///
/// **Why deleting the file is enough.** A running carplayd holds the pairings in memory and
/// `save_peer` persists the WHOLE map, so a survivor would write the deleted keys straight back.
/// It cannot survive: both callers request a wireless restart, and `wireless_down` reaps carplayd
/// (`pkill -f "[a]irplayd"`) whenever the wireless session owns it, so it reloads from the absent
/// file. Absent is also carplayd's normal cold-start case ("peerstore: none ... (fresh)").
fn forget_airplay_peers() {
    match std::fs::remove_file(PEER_STORE) {
        Ok(()) => eprintln!("[ocbmd] mgmt: cleared AirPlay pairings ({PEER_STORE}) — next connect re-pairs"),
        // Already absent is the desired state, not a failure; anything else is worth naming.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("[ocbmd] mgmt: could NOT clear {PEER_STORE}: {e}"),
    }
}

/// Ask the supervisor to bounce btd (it watches this flag).
fn request_wireless_restart() {
    let _ = std::fs::write(WIRELESS_RESTART_FLAG, "1");
}

/// Minimal JSON string escaping — used for the two free-form file-sourced values (serial, transport) so
/// a stray `"`/`\`/control char can never malform the info snapshot. The other string fields (MACs,
/// derived name) are provably hex-only. Cheap: returns the input unchanged in the common case.
fn json_escape(s: &str) -> String {
    if !s.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20) {
        return s.to_string();
    }
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// Land the host's ephemeral YAML config for carplayd to read. Written atomically (`.tmp` + rename) so
/// carplayd never reads a half-written file. An empty config removes the file (fall back to the box
/// default) rather than leaving a zero-byte one.
fn write_cfg_file(bytes: &[u8]) {
    if bytes.is_empty() {
        clear_cfg_file();
        return;
    }
    let tmp = format!("{CARPLAY_CFG_FILE}.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, CARPLAY_CFG_FILE);
    }
}

/// Remove the ephemeral config so it can't outlive the session (STOP / heartbeat-loss / startup).
// --- The one-file install's state (ccpa/installer/): once.sh writes `trial`, MGMT_INSTALL_CONFIRM
// moves it to `confirmed`, ocbm_finish.sh to `final`, and ocbm_revert.sh removes it (stock).
// The `cfg(test)` paths for the same reason as `HOST_PRESENT_FLAG`: the tests really write the mode
// file, and under the real names a `cargo test` on the box would confirm, finish or revert a live trial.
#[cfg(not(test))]
const INSTALL_MODE_FILE: &str = "/script/ocbm_mode";
#[cfg(test)]
const INSTALL_MODE_FILE: &str = "/tmp/ocbmd_selftest_ocbm_mode";
#[cfg(not(test))]
const INSTALL_REVERT: &str = "/script/ocbm_revert.sh";
#[cfg(test)]
const INSTALL_REVERT: &str = "/tmp/ocbmd_selftest_no_such_revert.sh";
#[cfg(not(test))]
const INSTALL_FINISH: &str = "/script/ocbm_finish.sh";
#[cfg(test)]
const INSTALL_FINISH: &str = "/tmp/ocbmd_selftest_no_such_finish.sh";

/// The install mode reported in MGMT_INFO: `trial`, `confirmed`, `final`, or `none` (no one-file
/// install: a box converted with ocbm_install.sh).
fn install_mode(path: &str) -> &'static str {
    match std::fs::read_to_string(path).as_deref().map(str::trim) {
        Ok("trial") => "trial",
        Ok("confirmed") => "confirmed",
        Ok("final") => "final",
        _ => "none",
    }
}

/// The boot radio preload's off flag (radio_hal.sh do_preload): its guard writes "guard: ..." after unfinished preloads,
/// an owner's is empty. Reported in MGMT_INFO ("preload") so a Carlink log shows a preload the guard switched off.
#[cfg(not(test))]
const PRELOAD_OFF_FILE: &str = "/script/radio_preload_off";
#[cfg(test)]
const PRELOAD_OFF_FILE: &str = "/tmp/ocbmd_selftest_radio_preload_off";

fn preload_state(path: &str) -> &'static str {
    match std::fs::read_to_string(path) {
        Err(_) => "on",
        Ok(s) if s.starts_with("guard") => "off_guard",
        Ok(_) => "off_owner",
    }
}

/// MGMT_INSTALL_CONFIRM: `trial` -> `confirmed`, written `.new` + rename on the same filesystem, so a
/// power cut leaves the old word or the new one, never a torn file. Ok(true) = confirmed now;
/// Ok(false) = already `confirmed` or `final`; Err = no one-file install to confirm.
fn confirm_install(path: &str) -> Result<bool, String> {
    match install_mode(path) {
        "trial" => {
            let tmp = format!("{path}.new");
            std::fs::write(&tmp, b"confirmed\n")
                .and_then(|()| std::fs::rename(&tmp, path))
                .map_err(|e| format!("could not write {path}: {e}"))?;
            unsafe { libc::sync() };
            Ok(true)
        }
        "confirmed" | "final" => Ok(false),
        _ => Err("no one-file install on this box".into()),
    }
}

/// A confirmed trial's session has ended: start the finish, which waits out a grace in which a
/// reconnecting app cancels it, then removes the Carlinkit stack. Detached, so ocbmd never waits on
/// it (SIGCHLD is SIG_IGN, so it leaves no zombie).
fn start_install_finish() {
    if !std::path::Path::new(INSTALL_FINISH).exists() {
        return;
    }
    eprintln!("[ocbmd] install: the confirmed session ended — starting {INSTALL_FINISH}");
    let _ = std::process::Command::new("sh")
        .args(["-c", &format!("setsid sh {INSTALL_FINISH} --after-session >> /tmp/box.log 2>&1 &")])
        .spawn();
}

/// A host is gone: a confirmed trial's session is over, so start the finish. `go_idle` and the
/// transport-loss exits ([`clear_session_state_for_exit`]) both decide here.
fn finish_if_confirmed(mode_file: &str, start: impl FnOnce()) {
    if install_mode(mode_file) == "confirmed" {
        start();
    }
}

// --- Updating OCBM in place (ccpa/installer/ocbm_update.sh, MGMT_UPDATE): the host pushes a package
// to UPDATE_PACKAGE over CH_FILE and names its SHA-256; the script places it as a trial that the
// dispatcher keeps or undoes at the next start. The journal and the last outcome live in /etc/ocbm.
// The `cfg(test)` paths for the same reason as the install's: a `cargo test` on the box must not start
// or report a real update.
#[cfg(not(test))]
const UPDATE_PACKAGE: &str = "/tmp/ocbm-update.tgz";
#[cfg(test)]
const UPDATE_PACKAGE: &str = "/tmp/ocbmd_selftest_update.tgz";
#[cfg(not(test))]
const UPDATE_SCRIPT: &str = "/script/ocbm_update.sh";
#[cfg(test)]
const UPDATE_SCRIPT: &str = "/tmp/ocbmd_selftest_no_such_update.sh";
#[cfg(not(test))]
const UPDATE_PENDING: &str = "/etc/ocbm/update_pending";
#[cfg(test)]
const UPDATE_PENDING: &str = "/tmp/ocbmd_selftest_update_pending";
#[cfg(not(test))]
const UPDATE_RESULT: &str = "/etc/ocbm/update_result";
#[cfg(test)]
const UPDATE_RESULT: &str = "/tmp/ocbmd_selftest_update_result";

/// MGMT_UPDATE's argument: the package's SHA-256 as 64 hex digits, lower-cased; None for anything else.
fn update_hash(arg: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(arg).ok()?.trim();
    (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

/// MGMT_INFO's "update": `installing` while the script swaps files in (a journal with no "placed"
/// yet), `trial` until the next start's self-test decides, then the last outcome (`committed`,
/// `rolled_back`, `refused`), or `none`.
fn update_state(pending: &str, result: &str) -> &'static str {
    if let Ok(journal) = std::fs::read_to_string(pending) {
        return if journal.lines().any(|l| l == "placed") { "trial" } else { "installing" };
    }
    match std::fs::read_to_string(result).ok().as_deref().and_then(|r| r.split_whitespace().next()) {
        Some("committed") => "committed",
        Some("rolled_back") => "rolled_back",
        Some("refused") => "refused",
        _ => "none",
    }
}

/// The SHA-256 of `path` in lower-case hex, from busybox `sha256sum` (no hashing crate in ocbmd);
/// None when the file is missing or can't be read.
fn file_sha256(path: &str) -> Option<String> {
    if !std::path::Path::new(path).is_file() {
        return None;
    }
    let out = child_stdout("sha256sum", &[path], Duration::from_secs(20))?;
    let hex = String::from_utf8_lossy(&out).split_whitespace().next()?.to_ascii_lowercase();
    (hex.len() == 64).then_some(hex)
}

/// MGMT_UPDATE: start ocbm_update.sh on the pushed package once its SHA-256 is the one the host named.
/// Detached, like the finish (SIGCHLD is SIG_IGN, so it leaves no zombie); the script restarts the box
/// once the update is placed, or records why it refused. False = nothing started.
fn start_update(want: &str) -> bool {
    if !std::path::Path::new(UPDATE_SCRIPT).exists() {
        eprintln!("[ocbmd] update: refused: no {UPDATE_SCRIPT} on this box");
        return false;
    }
    match file_sha256(UPDATE_PACKAGE) {
        Some(have) if have == want => {}
        Some(have) => {
            eprintln!("[ocbmd] update: refused: {UPDATE_PACKAGE} has SHA-256 {have}, not {want}");
            return false;
        }
        None => {
            eprintln!("[ocbmd] update: refused: no {UPDATE_PACKAGE} to install");
            return false;
        }
    }
    let _ = std::fs::remove_file(UPDATE_RESULT); // the next outcome reported is this update's
    eprintln!("[ocbmd] update: package {want} checked — starting {UPDATE_SCRIPT}");
    let _ = std::process::Command::new("sh")
        .args(["-c", &format!("setsid sh {UPDATE_SCRIPT} {UPDATE_PACKAGE} >> /tmp/box.log 2>&1 &")])
        .spawn();
    true
}

fn clear_cfg_file() {
    let _ = std::fs::remove_file(CARPLAY_CFG_FILE);
}

/// [`write_flag_atomic`] for [`HOST_PRESENT_FLAG`] where it may go to 1, and then the uptime it did so at
/// ([`HOST_PRESENT_UPTIME`]): the clock is read before the flag is written, the file after, so the flag goes out
/// when it did. Instrumentation: a failed stamp only costs the timeline its values.
fn write_presence_flag(present: bool) {
    let at = if present { box_common::timeline::now_ms() } else { None };
    write_flag_atomic(HOST_PRESENT_FLAG, present);
    if let Some(ms) = at {
        box_common::timeline::write_origin(HOST_PRESENT_UPTIME, ms);
    }
}

/// Write the presence flag atomically (`.tmp` + rename) so a concurrent shell `cat` in the supervisor
/// never reads an empty/partial file (which it would misread as "gone" and tear down a live session).
fn write_flag_atomic(path: &str, present: bool) {
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, if present { b"1" } else { b"0" }).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// A byte FIFO drained to the accessory fd with an O(1) read cursor — the consumed prefix is NOT
/// front-shifted per partial USB write (that was O(n²) on a multi-hundred-KB 4K frame; audit M-b). The
/// prefix is reclaimed cheaply when the queue fully drains, or compacted once it grows past a threshold.
#[derive(Default)]
struct OutQueue {
    buf: Vec<u8>,
    cursor: usize, // bytes already written to the fd; live data is buf[cursor..]
}
impl OutQueue {
    /// Bytes still pending (excludes the already-sent prefix).
    fn len(&self) -> usize {
        self.buf.len() - self.cursor
    }
    fn is_empty(&self) -> bool {
        self.cursor >= self.buf.len()
    }
    /// Reclaim the consumed prefix (on full-drain, or once it's large) so `buf` can't grow without
    /// bound across many partial drains. A file pull holds up to ~1 MiB pending here; the 64 KiB
    /// threshold keeps `buf` at pending + at-most-64 KiB rather than pending + everything ever sent.
    fn reclaim(&mut self) {
        if self.cursor >= self.buf.len() {
            self.buf.clear();
            self.cursor = 0;
        } else if self.cursor > 65536 {
            self.buf.drain(0..self.cursor);
            self.cursor = 0;
        }
    }
    /// Frame a message DIRECTLY into the queue tail: header on the stack, payload copied once —
    /// replaces the old frame-into-scratch-then-copy-into-queue double copy.
    fn push_frame(&mut self, ch: u16, flags: u8, seq: u32, payload: &[u8]) {
        self.reclaim();
        // Checked framing (audit Fix #3): the single funnel for every queued frame. An oversized payload
        // would build a header the receiver's Reassembler rejects, silently dropping the frame on this
        // RELIABLE stream (and churning resync) — so drop the whole message LOUDLY here rather than queue
        // a corrupt frame. Callers already cap their reads; this net stops a future uncapped caller from
        // regressing silently.
        if let Err(e) = p::try_frame_into(&mut self.buf, ch, flags, seq, payload) {
            eprintln!("[ocbmd] dropping oversized frame on ch {ch}: {} B > {} B max", e.len, e.max);
        }
    }
    /// Queue a frame whose first `already` bytes were ALREADY written to the fd by a partial vectored write
    /// (opt #1 fast-path spill). Requires an EMPTY queue (the fast path only fires on a frame boundary), so
    /// the frame lands at buf[0..]; `cursor = already` makes `drain_to` resume exactly where writev stopped.
    /// The re-queued header is byte-identical to what writev sent (both via ocbm-proto's header builder).
    fn push_partial(&mut self, ch: u16, flags: u8, seq: u32, payload: &[u8], already: usize) {
        debug_assert!(self.is_empty(), "push_partial on a non-empty queue would corrupt frame order");
        self.push_frame(ch, flags, seq, payload); // reclaim() empties buf → frame at [0..], cursor 0
        self.cursor = already.min(self.buf.len());
    }
    fn clear(&mut self) {
        self.buf.clear();
        self.cursor = 0;
    }
    /// Write as much as the device accepts.
    fn drain_to(&mut self, acc: &mut File) -> Drain {
        let start = self.cursor;
        while self.cursor < self.buf.len() {
            match acc.write(&self.buf[self.cursor..]) {
                Ok(0) => break,
                Ok(w) => self.cursor += w,
                Err(_) => break, // WouldBlock or error: retry next loop pass
            }
        }
        if self.cursor >= self.buf.len() {
            self.buf.clear();
            self.cursor = 0;
            Drain::Done
        } else if self.cursor > start {
            Drain::Partial // rested mid-frame: this queue now owns the wire
        } else {
            Drain::Blocked // wrote nothing: still on a frame boundary
        }
    }
}

/// Outcome of one drain attempt. The `Partial` vs `Blocked` distinction is what makes the
/// frame-ownership tracking in [`Daemon::drain`] precise: only a queue that actually wrote SOME of a
/// frame can be resting mid-frame, so only that case may claim the wire and invert priority.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Drain {
    Done,
    Partial,
    Blocked,
}
impl Drain {
    fn done(self) -> bool {
        self == Drain::Done
    }
}

/// Which output queue is currently resting MID-FRAME on the shared accessory fd.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wire {
    Hi,
    Audio,
    Video,
    AltVideo,
    Tunnel,
    Console,
    Log,
    Lo,
}

impl Daemon {
    /// Frame directly into the target priority queue and enqueue (never blocks). The seq is consumed up
    /// front so a capped/resync-dropped frame still advances it, exactly as the old frame-then-drop did.
    fn send(&mut self, ch: u16, flags: u8, payload: &[u8]) {
        let n = p::HDR_LEN + payload.len();
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        if ch == p::CH_CTRL {
            // Reliable priority queue. Capped so a stalled host can't OOM the box; on
            // overflow we clear it (pathological — a control frame lost beats the whole daemon OOM-killed).
            // Worst-case resident: CAP + up-to-64 KiB reclaim prefix + one 16 B header — the same bound
            // the A/V queues already accept, so the OOM-backstop reasoning is unaffected.
            if self.out_hi.len() + n <= OUT_QUEUE_CAP {
                self.out_hi.push_frame(ch, flags, seq, payload);
            } else {
                self.out_hi.clear();
                // The queue we may have been mid-frame on just lost its remaining bytes; release
                // ownership or drain() would wait forever for a frame that no longer exists. (The
                // already-written partial tail is unavoidable here — the receiver resyncs on magic.
                // This is the pathological OOM-backstop path, not a normal one.)
                if self.wire_owner == Some(Wire::Hi) {
                    self.wire_owner = None;
                }
                eprintln!("[ocbmd] out_hi cap hit ({OUT_QUEUE_CAP} B) — cleared (host stalled?)");
            }
        } else if ch == p::CH_CONSOLE {
            // CH_CONSOLE has its OWN queue drained AFTER audio/video (audit B3): the root console is
            // independent of projection, so a high-volume console (a left-running `dmesg -w`, a chatty log,
            // a large `cat`) sitting in out_hi would be drained strictly ahead of A/V and freeze 4K video +
            // audio for its duration. Same cap/clear/wire_owner discipline as out_hi; latency-critical
            // control frames (CTRL) stay at top priority above A/V.
            if self.out_console.len() + n <= OUT_QUEUE_CAP {
                self.out_console.push_frame(ch, flags, seq, payload);
            } else {
                self.out_console.clear();
                if self.wire_owner == Some(Wire::Console) {
                    self.wire_owner = None;
                }
                eprintln!("[ocbmd] out_console cap hit ({OUT_QUEUE_CAP} B) — cleared (console flood?)");
            }
        } else if ch == p::CH_LOG {
            // The tailer only frames what it has already checked will fit (it drops the OLDEST
            // pending entries instead — see `log_flush`), so this is a backstop, and it drops the
            // NEWEST frame rather than clearing a queue that may be resting mid-frame on the wire.
            // Clearing here would truncate a half-written frame for a diagnostics channel, which is
            // never worth making the host resync on magic.
            if self.out_log.len() + n <= LOG_QUEUE_CAP {
                self.out_log.push_frame(ch, flags, seq, payload);
            } else {
                for (src, lost) in count_log_entries(payload) {
                    self.log_drop(src, lost);
                }
            }
        } else if ch == p::CH_TUNNEL {
            // Route A's proxy tunnel: a TLS byte stream, so a frame is never dropped mid-stream. Its seam
            // is read-gated on this queue in the poll loop, as video is, so at most one chunk waits here
            // and a slow host backs the phone off over TCP; the cap is only the OOM backstop.
            if self.out_tunnel.len() + n <= OUT_QUEUE_CAP {
                self.out_tunnel.push_frame(ch, flags, seq, payload);
            } else {
                eprintln!("[ocbmd] out_tunnel cap hit ({OUT_QUEUE_CAP} B) — a tunnel frame dropped (read-gate skipped?)");
            }
            self.drain();
        } else if matches!(
            ch,
            p::CH_VIDEO | p::CH_ALT_VIDEO | p::CH_MEDIA_AUDIO | p::CH_ALT_AUDIO
        ) {
            // LIVE-UI (VNC) path — CarPlay is the screen NOW, not a replay. BACKPRESSURE, don't drop
            // (task #33 efficiency): the poll loop only pulls the next chunk for a given stream once THAT
            // stream's queue has drained, so a slow USB/host propagates back through the seam → carplayd →
            // the iPhone's screen socket, and the iPhone adapts its encode rate instead of us dropping
            // P-frames (which poisons the decoder until the next IDR). Per-stream queues keep the two
            // video streams independent (audit H1). OUT_QUEUE_CAP is only an OOM backstop, not a drop policy.
            self.drain();
            // FAST PATH (opt #1): on a true frame boundary — the fd is not mid-frame AND this stream's
            // queue is empty (the common case, since each A/V stream is gated to one in-flight frame) —
            // write [header][payload] STRAIGHT to the accessory's output pipe with writev, skipping the copy of the
            // payload into the out-queue. That copy is a ~64 KiB memcpy per chunk at dual 4K@60 and buys
            // nothing here (there is never a second frame to coalesce with). A partial write spills the
            // remainder into the queue + owns the wire, so drain() finishes it exactly as a queued frame;
            // WouldBlock / error / oversize fall through to the queued path unchanged.
            let q_empty = match ch {
                p::CH_VIDEO => self.out_video.is_empty(),
                p::CH_ALT_VIDEO => self.out_alt_video.is_empty(),
                _ => self.out_audio.is_empty(),
            };
            if self.wire_owner.is_none() && q_empty && payload.len() <= p::MAX_PAYLOAD {
                let mut hdr = [0u8; p::HDR_LEN];
                // `write_header` wants the PAYLOAD length; `n` is the TOTAL frame size (HDR_LEN + payload),
                // used for the cap checks. `total` = the bytes write_vectored actually sends = `n`.
                p::write_header(&mut hdr, ch, flags, seq, payload.len());
                let total = n;
                match self.acc.write_vectored(&[IoSlice::new(&hdr), IoSlice::new(payload)]) {
                    Ok(w) if w >= total => {
                        // Full zero-copy write — nothing queued.
                        if self.av_backpressured {
                            eprintln!("[ocbmd] live-A/V backpressure cleared ({} dropped total)", self.av_dropped);
                            self.av_backpressured = false;
                        }
                        return;
                    }
                    Ok(w) if w > 0 => {
                        // Partial: re-queue the whole frame with `w` bytes marked written, own the wire so
                        // drain() resumes THIS queue mid-frame (never interleaves another stream).
                        let wire = match ch {
                            p::CH_VIDEO => { self.out_video.push_partial(ch, flags, seq, payload, w); Wire::Video }
                            p::CH_ALT_VIDEO => { self.out_alt_video.push_partial(ch, flags, seq, payload, w); Wire::AltVideo }
                            _ => { self.out_audio.push_partial(ch, flags, seq, payload, w); Wire::Audio }
                        };
                        self.wire_owner = Some(wire);
                        self.drain(); // try to push the remainder now (matches the queued path's post-drain)
                        return;
                    }
                    _ => {} // Ok(0) / WouldBlock / error → fall through to the queued path below
                }
            }
            let q = match ch {
                p::CH_VIDEO => &mut self.out_video,
                p::CH_ALT_VIDEO => &mut self.out_alt_video,
                _ => &mut self.out_audio, // CH_MEDIA_AUDIO | CH_ALT_AUDIO
            };
            if q.len() + n <= OUT_QUEUE_CAP {
                q.push_frame(ch, flags, seq, payload);
                if self.av_backpressured {
                    // Recovered: the queue is accepting frames again — announce it once (was previously
                    // set true and never cleared, so recovery was never logged; audit LOW).
                    eprintln!(
                        "[ocbmd] live-A/V backpressure cleared ({} dropped total)",
                        self.av_dropped
                    );
                    self.av_backpressured = false;
                }
            } else {
                // Pathological (host wedged, read-gate somehow skipped): drop to avoid OOM.
                self.av_dropped = self.av_dropped.wrapping_add(1);
                if !self.av_backpressured {
                    eprintln!("[ocbmd] live-A/V queue cap hit on ch 0x{ch:04x} — host wedged?");
                    self.av_backpressured = true;
                }
            }
            self.drain();
        } else {
            // Reliable bulk (ECHO/IP/FILE/ETH/METADATA), capped against OOM. On overflow, do NOT drop a
            // single mid-message frame (#567): a bulk message can span several frames (e.g. a large
            // ECHO relayed frame-by-frame with the source SOM/EOM flags, ~line 1079), and dropping one
            // interior frame truncates the receiver's reassembly of that message into corruption.
            // Instead clear the queue (OOM-safe, like out_hi) and RESYNC — drop every subsequent bulk
            // frame until the next F_SOM — so the peer only ever sees whole messages, never an orphaned
            // head or tail.
            if self.lo_resync {
                if flags & p::F_SOM != 0 {
                    self.lo_resync = false; // a fresh message begins; fall through and enqueue it
                } else {
                    self.lo_dropped = self.lo_dropped.wrapping_add(1);
                    return; // still inside the truncated message; keep dropping
                }
            }
            if self.out_lo.len() + n <= OUT_QUEUE_CAP {
                self.out_lo.push_frame(ch, flags, seq, payload);
                if self.lo_capped {
                    eprintln!(
                        "[ocbmd] out_lo cap cleared ({} dropped total)",
                        self.lo_dropped
                    );
                    self.lo_capped = false;
                }
            } else {
                self.out_lo.clear();
                // Release wire ownership if out_lo held it — see the same note on the out_hi cap above.
                if self.wire_owner == Some(Wire::Lo) {
                    self.wire_owner = None;
                }
                // If this overflowing frame is itself a whole message (EOM set), the next frame starts
                // fresh so no resync is needed; otherwise drop the rest of this message up to its EOM.
                self.lo_resync = flags & p::F_EOM == 0;
                self.lo_dropped = self.lo_dropped.wrapping_add(1);
                if !self.lo_capped {
                    eprintln!("[ocbmd] out_lo cap hit ({OUT_QUEUE_CAP} B) — cleared + resyncing (host stalled)");
                    self.lo_capped = true;
                }
            }
        }
    }

    /// Non-blocking flush in strict priority order. Stops at the first queue that can't fully drain, so a
    /// mid-frame partial tail in a higher queue is never interleaved with a lower queue's frame on the
    /// shared accessory fd (which would truncate the "reliable" frame — receiver resyncs but loses it).
    fn drain(&mut self) {
        // QC 2026-07-25 (HIGH — frame splicing). The old strict-priority-with-early-return protected
        // LOWER queues from a HIGHER queue's partial tail (a higher queue always resumes itself first),
        // but NOT the converse, which is the case that actually happens: a mid-frame rest is the NORMAL
        // state for `out_video` under USB backpressure (multiple partial writes per 4K frame). Once
        // `out_video.drain_to()` rested mid-frame, the very next `drain()` wrote `out_hi` and
        // `out_audio` FIRST — splicing a complete CTRL/audio frame into the middle of the half-written
        // video frame. The receiver's reassembler then swallows the spliced frame inside the video
        // payload (both frames lost) and resyncs on magic; a spliced CTRL frame can silently eat a
        // CT_SESSION_EVENT. Audio pushes are frequent and never gated, so any mid-frame rest with
        // concurrent audio was a splice window.
        //
        // Fix: whichever queue is resting mid-frame OWNS the wire and must be finished to a frame
        // boundary before any other queue writes a byte. Queues only ever contain whole frames
        // (`send` -> `push` appends a complete framed message), so "fully drained" IS a frame boundary.
        // Only a `Partial` result claims ownership — a queue that wrote nothing is still on a boundary,
        // so a merely-blocked low-priority queue can't invert priority.
        if let Some(owner) = self.wire_owner {
            let done = match owner {
                Wire::Hi => self.out_hi.drain_to(&mut self.acc).done(),
                Wire::Audio => self.out_audio.drain_to(&mut self.acc).done(),
                Wire::Video => self.out_video.drain_to(&mut self.acc).done(),
                Wire::AltVideo => self.out_alt_video.drain_to(&mut self.acc).done(),
                Wire::Tunnel => self.out_tunnel.drain_to(&mut self.acc).done(),
                Wire::Console => self.out_console.drain_to(&mut self.acc).done(),
                Wire::Log => self.out_log.drain_to(&mut self.acc).done(),
                Wire::Lo => self.out_lo.drain_to(&mut self.acc).done(),
            };
            if !done {
                return; // still mid-frame — nothing else may touch the fd
            }
            self.wire_owner = None; // back on a frame boundary
        }

        // Strict priority. Order within A/V: audio first (low-latency, never behind a video frame),
        // then the two video streams independently.
        macro_rules! step {
            ($e:expr, $w:expr) => {
                match $e {
                    Drain::Done => {}
                    Drain::Partial => {
                        self.wire_owner = Some($w);
                        return;
                    }
                    Drain::Blocked => return,
                }
            };
        }
        step!(self.out_hi.drain_to(&mut self.acc), Wire::Hi);
        step!(self.out_audio.drain_to(&mut self.acc), Wire::Audio);
        // Strict priority: MAIN video (:9001) before the cluster lane (:9005). A fair-share alternation was
        // tried (perf 2026-08-09) to help the cluster, but it moved pacing jitter onto the primary display
        // (main went choppy) for no gain — the app-side decrypt decouple already cures the cluster's
        // starvation, so the box keeps main-first priority. Audio still drains ahead of both.
        step!(self.out_video.drain_to(&mut self.acc), Wire::Video);
        step!(self.out_alt_video.drain_to(&mut self.acc), Wire::AltVideo);
        // Route A's proxy tunnel after both video lanes: the phone's video it carries plays over CarPlay's,
        // but CarPlay's own screen must never wait behind a stream segment.
        step!(self.out_tunnel.drain_to(&mut self.acc), Wire::Tunnel);
        // CH_CONSOLE below A/V (audit B3) but above the bulk out_lo — interactive enough to beat ECHO/IP/
        // FILE/ETH, never at the expense of live video/audio.
        step!(self.out_console.drain_to(&mut self.acc), Wire::Console);
        // CH_LOG under CONSOLE and over the bulk queue: the log is a diagnostic, so it yields to
        // everything a user is looking at live, but it must not sit behind a 32 MiB file pull —
        // half its value is being able to watch the box while something else is going wrong.
        step!(self.out_log.drain_to(&mut self.acc), Wire::Log);
        step!(self.out_lo.drain_to(&mut self.acc), Wire::Lo);
    }
    /// Bounded wait for the accessory's output pipe to accept bytes — used by the paced flush loops so a
    /// backpressured fd is WAITED on (poll POLLOUT) instead of busy-spun on EAGAIN at 100% CPU.
    /// Capped at 100 ms per call so the caller's own deadline check stays live; errors and POLLERR
    /// just return (the caller's next drain()/deadline handles them).
    fn wait_acc_writable(&self, max: Duration) {
        let mut pfd = libc::pollfd {
            fd: self.acc.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        let ms = max.as_millis().clamp(1, 100) as libc::c_int;
        unsafe { libc::poll(&mut pfd, 1, ms) };
    }

    /// Transition the host-present signal. Mirrors to `/tmp/host_present` (the cross-process flag
    /// carplayd read to gate advertising + teardown) and notifies the host over CH_CTRL.
    /// No-op if unchanged, so it's cheap to call every watchdog tick.
    fn set_present(&mut self, present: bool) {
        if self.present == present {
            return;
        }
        self.present = present;
        write_presence_flag(present);
        if present {
            wake_supervisor(SUPERVISOR_PID_FILE);
        }
        if !present {
            self.present_cleared_at = Some(std::time::Instant::now());
        }
        let sev = if present {
            p::SEV_HOST_PRESENT
        } else {
            p::SEV_HOST_GONE
        };
        self.send(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SESSION_EVENT, sev]);
        eprintln!(
            "[ocbmd] session: host {}",
            if present { "PRESENT" } else { "GONE" }
        );
    }

    /// Cycle the supervisor's presence flag WITHOUT telling the host it went away.
    ///
    /// The re-ARM the supervisor needs is a GONE->PRESENT edge on `/tmp/host_present`; the
    /// `CT_SESSION_EVENT` that normally accompanies it is for the HOST, and on the replacement path
    /// the host is the one that just arrived. Sending it a `SEV_HOST_GONE` there is actively wrong:
    /// measured on hardware, the host reads it as "the box dropped us", retires its A/V lanes and
    /// schedules a re-subscribe — so the very cycle meant to bring projection up tore it down again,
    /// once per attempt. The host is left with the `SEV_HOST_PRESENT` the SUBSCRIBE handler already
    /// sends it, which is true and sufficient.
    fn rearm_presence_silently(&mut self) {
        write_flag_atomic(HOST_PRESENT_FLAG, false);
        // The host IS present — only the flag dips, and only long enough to be observable.
        self.present = true;
        self.rearm_deadline = Some(std::time::Instant::now() + REARM_HOLD);
        eprintln!("[ocbmd] session: presence dipped for the supervisor's re-ARM (host not signalled)");
    }

    /// Raise presence for a `CT_SUBSCRIBE` that found the box idle — holding the `/tmp/host_present`
    /// **0** back if the supervisor cannot have sampled it yet.
    ///
    /// The supervisor is edge-triggered on that flag at 1 Hz, so a 0 written and overwritten between
    /// two of its samples never existed as far as it is concerned. Since `CT_STOP` became an
    /// immediate teardown, a scripted quit->relaunch does exactly that: `go_idle` writes 0, the
    /// SUBSCRIBE ~100 ms later writes 1, the supervisor reads 1 -> 1, runs neither `wireless_down`
    /// nor `wireless_up`, and the new host is left subscribed against the DEAD session's carplayd —
    /// the teardown silently skipped. (A human relaunch is far too slow to hit this; a bench script
    /// hits it every time.)
    ///
    /// So when the GONE edge is younger than [`REARM_HOLD`] — the constant that already defines "how
    /// long the flag must read 0 for the supervisor to see it" — leave the flag at 0 and let
    /// `presence_tick` write it at the deadline. Deferral is measured from when the flag WENT to 0,
    /// not from now, so the hold is exactly one `REARM_HOLD` however late the SUBSCRIBE lands.
    ///
    /// Only the cross-process FLAG waits. `present` is true on return, the host gets its
    /// `SEV_HOST_PRESENT` immediately, and `CT_HELLO`/`HELLO_ACK` never touch presence at all — so
    /// nothing the host is waiting on is delayed. `presence_tick` writes `self.present` rather than a
    /// hardcoded true, so a teardown landing inside the hold cancels the raise instead of resurrecting
    /// a host that has gone away again (`go_idle` clears `rearm_deadline` for that reason).
    fn raise_presence(&mut self, now: Instant) {
        let hold_until = self
            .present_cleared_at
            .map(|t| t + REARM_HOLD)
            .filter(|d| *d > now);
        let Some(deadline) = hold_until else {
            self.set_present(true);
            return;
        };
        // Same state change as `set_present(true)` minus the flag write, which `presence_tick` owns
        // until `deadline`. `present` going true here is also what makes a SECOND SUBSCRIBE inside
        // the hold take the caller's `else if self.present` arm instead of this one: the deadline is
        // set once, so the supervisor still sees exactly one 0->1 edge and brings the session up once.
        self.present = true;
        self.rearm_deadline = Some(deadline);
        self.send(
            p::CH_CTRL,
            p::F_SOM | p::F_EOM,
            &[p::CT_SESSION_EVENT, p::SEV_HOST_PRESENT],
        );
        eprintln!(
            "[ocbmd] session: host PRESENT (flag raise held {:?} more so the supervisor sees the GONE edge)",
            deadline.duration_since(now)
        );
    }

    /// Full session teardown to idle: drop presence + subscription + ephemeral cfg and close the
    /// host-side relays (mic/input seams). THE host-gone routine —
    /// every way a session can end (`CT_STOP`, heartbeat loss) funnels through it so their teardown
    /// can't drift, and the `/tmp/host_present` 1->0 edge it writes is what makes the supervisor run
    /// its complete wireless teardown back to IDLE. (The transport-death exit paths cannot call it —
    /// the fd is gone — so `clear_session_state_for_exit` replays its pure file effects instead.)
    ///
    /// `notify_host` splits the one thing the two paths must NOT share (audit 3.4). On heartbeat loss
    /// the host may be alive-but-stalled, and `SEV_HOST_GONE` is its only cue to re-subscribe — the
    /// `CT_HEARTBEAT` handler re-presents only while `subscribed`, so suppressing it there would leave
    /// the box silently dropping a live app's beats forever. On a clean `CT_STOP` the host has, by
    /// definition, already detached: the frame is written into the gadget FIFO with no reader, sits
    /// there, and is the FIRST thing the NEXT host reads — observed as HELLO -> HOST_GONE ->
    /// HELLO_ACK within 8 ms, which the app reads as "the box dropped us" on a link that just came
    /// up. `CT_HELLO`'s queue-clear cannot retract it. So: go idle silently.
    fn go_idle(&mut self, notify_host: bool) {
        if notify_host {
            self.set_present(false);
        } else if self.present {
            // Same state change as `set_present(false)` — flag file included, since the supervisor
            // does need the GONE edge — minus the CH_CTRL send.
            self.present = false;
            write_flag_atomic(HOST_PRESENT_FLAG, false);
            self.present_cleared_at = Some(std::time::Instant::now());
            eprintln!("[ocbmd] session: host GONE (not signalled — it sent CT_STOP and left)");
        }
        self.subscribed = false;
        self.cfg.clear();
        // A latched replacement flag must not outlive the session that set it. It is consumed only by
        // the SUBSCRIBE handler, and a host can send HELLO without ever subscribing (a link-only
        // reattach that deliberately withholds the radio-wake edge), so a stale `true` could survive
        // to force an unwanted re-arm on a much later, unrelated SUBSCRIBE.
        self.host_replaced = false;
        // Likewise the reattach latch, and a re-key not yet applied: the next session's carplayd hands
        // its own keys when its seams first connect.
        self.host_reattached = false;
        self.rekey_av = false;
        // Same reasoning, one deadline over: a pending re-ARM dip must not outlive the session that
        // started it. `presence_tick` restores HOST_PRESENT_FLAG when this elapses, so leaving it set
        // through a teardown would reassert presence for a host we have just declared GONE -- and the
        // supervisor's L2/L3 escalation reads that flag as authoritative. Unreachable with today's
        // constants (REARM_HOLD 2s < HEARTBEAT_GRACE 10s, so the dip always resolves first), but
        // nothing enforces that ordering and raising REARM_HOLD would silently open it — and a
        // CT_STOP now tears down with no grace at all, so the dip can be in flight when it lands.
        self.rearm_deadline = None;
        clear_cfg_file();
        // App loss resets the CT_RADIO inhibit: the next session's pushed config governs radios
        // afresh (docs/carplay/04_CAPABILITIES_AND_CONFIG.md — no stale app commands survive the app).
        let _ = std::fs::remove_file(RADIO_OFF_FLAG);
        // Drop the mic + input seams (audit B3): they connect to the departed session's carplayd, and
        // `ensure_mic_seam` only reconnects when the socket is None — a stale seam would otherwise persist
        // until the old carplayd EOFs, delaying the next session's uplink gate.
        self.mic_sock = None;
        self.mic_rx.clear();
        self.mic_uplink_on = false; // the host that was gated ON is the one leaving
        self.input_sock = None;
        // Stop streaming the log and drop what was buffered for a host that is no longer there.
        // The file itself keeps being capped — log_tick runs unsubscribed for exactly that reason.
        self.log_reset();
        // The session is over: what its phone said is no next host's.
        self.meta_keep.clear();
        // The one-file install: the session after the confirm is over, so stock goes now.
        finish_if_confirmed(INSTALL_MODE_FILE, start_install_finish);
    }

    /// Watchdog: called each poll tick. If subscribed but the last heartbeat is older than the grace,
    /// declare the host gone (crash / stalled transport the backpressure path alone can't distinguish).
    ///
    /// Takes `now` from the caller: `Instant::now()` is a real syscall on this kernel-3.14 box (no
    /// vDSO for clock_gettime on armv7 there), and this runs on EVERY poll wake — thousands/sec
    /// during A/V. One timestamp per dispatch pass, shared with phone_tick/pairing_code_tick.
    fn presence_tick(&mut self, now: Instant) {
        // Restore the flag once the dip has been visible for a full supervisor poll.
        if let Some(d) = self.rearm_deadline {
            if now >= d {
                self.rearm_deadline = None;
                // Mirror `present`, do NOT hardcode true: the flag is a view of daemon state, and a
                // deadline that outlived its session (see go_idle) must not be able to invent one.
                write_presence_flag(self.present);
                // The supervisor then sees the host this tick, not on its next 1 s one (the Mac's review of bbd29f3, A7).
                if self.present {
                    wake_supervisor(SUPERVISOR_PID_FILE);
                }
                eprintln!(
                    "[ocbmd] session: presence flag restored to {} — supervisor should be re-ARMing",
                    self.present
                );
            }
        }
        if self.subscribed && self.present {
            if let Some(hb) = self.last_hb {
                if now.duration_since(hb) >= HEARTBEAT_GRACE {
                    eprintln!(
                        "[ocbmd] session: heartbeat lost (> {:?}) — host gone",
                        HEARTBEAT_GRACE
                    );
                    // Past grace = the session is over; return fully idle (docs/carplay/02_SESSION_LIFECYCLE.md). Signalled: the
                    // host may still be listening and this is its cue to re-subscribe (audit 3.4). M2: the adapter's own
                    // session goes on parked instead, for a host to attach.
                    if self.selfs.is_some() {
                        self.self_session_host_left("its heartbeat stopped", true);
                    } else {
                        self.go_idle(true);
                    }
                }
            }
        }
        self.self_session_tick(now);
        self.keeper_tick(now);
        self.phone_tick(now);
        self.pairing_code_tick(now);
        self.bt_phase_tick(now);
        self.proj_mode_tick(now);
        self.phone_ident_tick(now);
        self.forget_pending_tick(now);
        self.box_health_tick(now);
        self.log_tick(now);
        self.health_tick(now);
        if let Some(r) = self.scan.tick(now) {
            self.send(p::CH_MGMT, p::F_SOM | p::F_EOM, &r);
        }
    }

    /// One line describing every queue depth, every drop counter and the last `CT_BOX_HEALTH`
    /// bitmask. Pure formatting — no I/O and no state change — so it is asserted on directly.
    ///
    /// `video` is both video queues summed: the split is a scheduling detail (per-seam gating), and
    /// what this line answers is "is the wire keeping up".
    ///
    /// `probe_stale=1` appears only when the `bt_probe` thread has stopped publishing (wedged in the
    /// kernel, or never started). Without it a wedged probe is invisible: `bh` just loses two bits,
    /// which is indistinguishable from a radio that is genuinely down.
    fn health_line(&self, now: Instant) -> String {
        format!(
            "[ocbmd] health hi={} audio={} video={} console={} log={} lo={} dropped=av:{},lo:{},log:{},input:{} hb_age={} bh={}{}",
            self.out_hi.len(),
            self.out_audio.len(),
            self.out_video.len() + self.out_alt_video.len(),
            self.out_console.len(),
            self.out_log.len(),
            self.out_lo.len(),
            self.av_dropped,
            self.lo_dropped,
            self.log.dropped_pending(),
            self.input_dropped,
            match self.last_hb {
                Some(hb) => format!("{}s", now.duration_since(hb).as_secs()),
                None => "-".to_string(),
            },
            match self.box_health {
                Some(f) => format!("{f:#04x}"),
                None => "-".to_string(),
            },
            if self.bt.snapshot().2 { "" } else { " probe_stale=1" },
        )
    }

    /// Emit [`Daemon::health_line`] once per [`HEALTH_LOG_INTERVAL`] while a host is subscribed.
    ///
    /// Throttled on an `Instant`, not on a tick count: this runs on EVERY poll wake — thousands per
    /// second during A/V — and a per-tick line would be the log flood it exists to diagnose.
    fn health_tick(&mut self, now: Instant) {
        if !self.subscribed {
            // Clear the throttle so the next session's first line is immediate rather than up to
            // 30 s late on a deadline inherited from the previous one.
            self.last_health_log = None;
            return;
        }
        if let Some(prev) = self.last_health_log {
            if now.duration_since(prev) < HEALTH_LOG_INTERVAL {
                return;
            }
        }
        self.last_health_log = Some(now);
        eprintln!("{}", self.health_line(now));
        // The Wi-Fi holder's link beside it (ADDENDUM 8 (b)): what each way last carried, and the socket's own view.
        if let Some(Via::Wifi(id)) = self.wifi.via {
            if let Some(i) = self.wifi.link_index(id) {
                eprintln!("[ocbmd] wifi: link {id} at uptime {} s: {}", uptime_text(), self.wifi.links[i].stats_line());
            }
        }
    }

    /// Report the box's own readiness to the host as `CT_BOX_HEALTH`, on change.
    ///
    /// Same discipline as the other mirrors — changes only, throttled, re-emitted to a fresh host —
    /// but unlike them this is not mirroring a file the supervisor wrote. It samples the same sources
    /// `box_info_json` uses, so the two can never disagree, and collapses them to a bitmask because
    /// this can fire during a live A/V session and must stay cheap.
    ///
    /// 2 s, not 500 ms: the inputs are a /proc walk and a statvfs, and none of them change fast. A
    /// daemon dying is worth knowing about within a couple of seconds, not within half of one.
    fn box_health_tick(&mut self, now_t: std::time::Instant) {
        if !self.subscribed {
            return;
        }
        if let Some(prev) = self.last_box_health_check {
            if now_t.duration_since(prev) < Duration::from_secs(2) {
                return;
            }
        }
        self.last_box_health_check = Some(now_t);

        let procs = running_procs(&["iap2d", "carplayd", "btd", "hostapd"]);
        let (total_kb, free_kb) = rootfs_stats_kb();
        // 5% or 2 MB, whichever is larger. The box writes its ephemeral session YAML, its logs and
        // its hostapd.conf to rootfs; running it to zero fails a session in ways that look like
        // anything but a full disk.
        let floor_kb = std::cmp::max(total_kb / 20, 2048);
        let mut f = 0u8;
        // Both Bluetooth bits are LOADS from the `bt_probe` thread's atomics — this thread never
        // probes the controller itself. `hci0_up()` blocks uninterruptibly while `hci_unregister_dev`
        // holds the HCI locks and `ssp_enabled()` forks `hciconfig`; either one inline here stops USB,
        // the heartbeat and A/V with no exit and therefore no respawn (see [`BtProbe`]).
        //
        // The bits report UP+RUNNING, not merely "the sysfs node exists" — see [`hci0_up`]. The
        // node-exists test that replaced survived `hciconfig hci0 down` (wireless_down deliberately
        // leaves the module attached), so it could not see a mid-session hci-down at all.
        //
        // A sample older than BT_SAMPLE_MAX_AGE_MS is UNKNOWN and clears both bits: a wedged probe
        // must not keep asserting the last-known-good controller state at the host.
        let (hci_up, ssp, _fresh) = self.bt.snapshot();
        if hci_up {
            f |= p::BH_HCI_PRESENT;
        }
        if ssp {
            f |= p::BH_SSP;
        }
        if procs[0] {
            f |= p::BH_IAP2D;
        }
        if procs[1] {
            f |= p::BH_AIRPLAYD;
        }
        if procs[2] {
            f |= p::BH_CARPLAY_WIRELESS;
        }
        if procs[3] {
            f |= p::BH_WLAN_AP;
        }
        if free_kb >= floor_kb {
            f |= p::BH_ROOTFS_OK;
        }
        if std::path::Path::new(PAIR_WINDOW_FILE).exists() {
            f |= p::BH_PAIR_WINDOW;
        }

        if Some(f) != self.box_health {
            let replay = self.box_health.is_none();
            self.box_health = Some(f);
            self.send(p::CH_CTRL, mirror_flags(replay), &[p::CT_BOX_HEALTH, f]);
            eprintln!("[ocbmd] box health -> host: {f:#04x}");
        }
    }

    /// Mirror carplayd's `/tmp/phone_identity` to the host as `CT_PHONE_IDENT`.
    ///
    /// The file is written once per session from the phone's own AirPlay SETUP plist, and carries the
    /// name the user gave the device plus its `deviceID` — the BR/EDR MAC, which is what lets the app
    /// say WHICH bonded phone from `MGMT_INFO` is the live one. Same discipline as the other mirrors:
    /// changes only, throttled once latched, and never forwarded torn (carplayd renames it into
    /// place, so a read either sees the whole document or the previous one).
    ///
    /// A rewrite counts as a change even when the document is the same (2026-11-01 bench): the file
    /// outlived its session then, so a fresh host was first replayed the LAST session's phone, and when that
    /// same phone then connected the unchanged text sent nothing — the host never learned it was live.
    /// carplayd rewrites the file at every session's SETUP, so its modification time marks a new session.
    ///
    /// Since 2026-11-02 the file goes when its session does (carplayd clears it at the session's end, and
    /// whatever kills carplayd clears it too), so the host is sent an empty identity, "no phone", then; and
    /// a host connecting between sessions is no longer told the last phone is live.
    fn phone_ident_tick(&mut self, now_t: std::time::Instant) {
        if !self.subscribed {
            return;
        }
        if self.phone_ident.is_some() {
            if let Some(prev) = self.last_phone_ident_check {
                if now_t.duration_since(prev) < Duration::from_millis(500) {
                    return;
                }
            }
        }
        self.last_phone_ident_check = Some(now_t);
        // Absent file => "" (no identity known yet). A torn read cannot happen (atomic rename), but an
        // oversized one is refused rather than framed: this rides one CH_CTRL frame.
        let now = std::fs::read_to_string(PHONE_IDENT_FILE)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if now.len() > 1024 {
            return;
        }
        let written = std::fs::metadata(PHONE_IDENT_FILE).and_then(|m| m.modified()).ok();
        if phone_ident_due(&now, written, self.phone_ident.as_deref(), self.phone_ident_written) {
            let replay = self.phone_ident.is_none();
            self.phone_ident = Some(now.clone());
            self.phone_ident_written = written;
            let mut a = Vec::with_capacity(1 + now.len());
            a.push(p::CT_PHONE_IDENT);
            a.extend_from_slice(now.as_bytes());
            self.send(p::CH_CTRL, mirror_flags(replay), &a);
            eprintln!("[ocbmd] phone identity -> host: {now}");
        }
    }

    /// A forget made while another phone's session was live ([`forget_device`]): once no session is
    /// live, clear the AirPlay pairings and restart btd, as a forget does at once otherwise. Asked every 5 s,
    /// only while one waits.
    fn forget_pending_tick(&mut self, now_t: Instant) {
        if let Some(prev) = self.last_forget_check {
            if now_t.duration_since(prev) < Duration::from_secs(5) {
                return;
            }
        }
        self.last_forget_check = Some(now_t);
        if !std::path::Path::new(FORGET_PENDING_FLAG).exists() {
            return;
        }
        if matches!(btd_session(), Some((true, _))) {
            return;
        }
        eprintln!("[ocbmd] mgmt: no session live; finishing the earlier forget (AirPlay pairings, wireless restart)");
        forget_airplay_peers();
        request_wireless_restart();
        let _ = std::fs::remove_file(FORGET_PENDING_FLAG);
    }

    /// Mirror the ssp_agent's `/tmp/pairing_code` flag to the host as a `CT_PAIRING_CODE` message on each
    /// change: a non-empty payload is the 6-digit SSP Numeric-Comparison code to DISPLAY for the user to
    /// match against the iPhone; an empty payload clears it (pairing done, or Just-Works never wrote one).
    /// Same throttle/transition discipline as `phone_tick` (the file changes only during pairing).
    fn pairing_code_tick(&mut self, now_t: Instant) {
        if !self.subscribed {
            return;
        }
        if self.pairing_code.is_some() {
            if let Some(prev) = self.last_pairing_check {
                if now_t.duration_since(prev) < Duration::from_millis(500) {
                    return;
                }
            }
        }
        self.last_pairing_check = Some(now_t);
        // Absent file → "" (no code). A present file → its trimmed 6-digit content.
        let now = std::fs::read_to_string(PAIRING_CODE_FILE)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if Some(&now) != self.pairing_code.as_ref() {
            let replay = self.pairing_code.is_none();
            self.pairing_code = Some(now.clone());
            let mut pl = vec![p::CT_PAIRING_CODE];
            pl.extend_from_slice(now.as_bytes()); // empty = clear/hide
            self.send(p::CH_CTRL, mirror_flags(replay), &pl);
            if now.is_empty() {
                eprintln!("[ocbmd] pairing code cleared");
            } else {
                eprintln!("[ocbmd] pairing code -> host: {now}");
            }
        }
    }

    /// Forward the host's `CT_PAIR_CONFIRM` answer to btd's control port as one
    /// newline-terminated JSON request. Body split out as [`pair_answer_request`] so the exact wire
    /// text is testable without a socket — the reader on the far side is a `read_line`, so the
    /// trailing newline is load-bearing.
    /// newline-terminated JSON request (`crates/vendor/wireless/src/control.rs`).
    ///
    /// BOUNDED and fire-and-forget, like every other loopback write on this thread: `connect_seam`
    /// caps the connect, a 250 ms `SO_SNDTIMEO` caps the write, and the response is never read. The
    /// poll loop also carries the host heartbeats, so a wedged or absent wireless daemon must cost a
    /// bounded stall, not a torn-down session: an unbounded box-side wait once stalled dispatch past
    /// HEARTBEAT_GRACE and tore down a healthy session. A failure
    /// is logged and dropped: the SSP agent falls back to its own 55 s deadline and replies NO, which
    /// is the same outcome the user asked for on a Cancel and a safe one on a Pair.
    fn send_pair_answer(&mut self, accept: bool) {
        let verb = if accept { "PAIR" } else { "CANCEL" };
        let Some(mut s) = connect_seam(WIRELESS_CONTROL_ADDR, Duration::from_millis(250)) else {
            eprintln!(
                "[ocbmd] pair confirm: {verb} — btd control port {WIRELESS_CONTROL_ADDR} \
                 unreachable (answer dropped; the box will time the prompt out)"
            );
            return;
        };
        let _ = s.set_nonblocking(false); // connect_seam hands back a non-blocking socket
        let _ = s.set_write_timeout(Some(Duration::from_millis(250)));
        match s.write_all(pair_answer_request(accept).as_bytes()) {
            Ok(()) => eprintln!("[ocbmd] pair confirm: {verb} -> btd"),
            Err(e) => eprintln!("[ocbmd] pair confirm: {verb} — write failed: {e} (answer dropped)"),
        }
    }

    /// Mirror `/tmp/bt_phase` to the host as `CT_BT_PHASE` on each change.
    ///
    /// Exists because the host is not in the Bluetooth loop at all — the box owns the radio, and
    /// `SEV_PHONE_*` report the box's own USB bus, not BT. Without this a host app has no signal
    /// between `CT_SUBSCRIBE` and the phone appearing on Wi-Fi, which is the longest phase of the
    /// whole session; it could only poll `/tmp/wl.log` over a debug console.
    ///
    /// Same discipline as [`Self::pairing_code_tick`]: changes only, throttled once latched.
    fn bt_phase_tick(&mut self, now_t: std::time::Instant) {
        if !self.subscribed {
            return;
        }
        if self.bt_phase.is_some() {
            if let Some(prev) = self.last_bt_phase_check {
                if now_t.duration_since(prev) < Duration::from_millis(500) {
                    return;
                }
            }
        }
        self.last_bt_phase_check = Some(now_t);
        // Absent or unparseable => IDLE. A torn read must never be forwarded as a phase.
        let now = std::fs::read_to_string(BT_PHASE_FILE)
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .unwrap_or(p::BTP_IDLE);
        if Some(now) != self.bt_phase {
            let replay = self.bt_phase.is_none();
            self.bt_phase = Some(now);
            self.send(p::CH_CTRL, mirror_flags(replay), &[p::CT_BT_PHASE, now]);
            eprintln!("[ocbmd] bt phase -> host: {now}");
        }
    }

    /// Stream `/tmp/box.log` to the host on CH_LOG, and keep that file under its cap.
    ///
    /// Deliberately on the existing periodic tick rather than a thread: the same `Instant`-gated
    /// pattern as the `/tmp/bt_phase` and `/tmp/phone_identity` mirrors above, on the one dispatch
    /// thread, so it cannot race the A/V queues or the MFi relay.
    ///
    /// Unlike those mirrors this runs while UNSUBSCRIBED too. The cap is not a streaming concern:
    /// `/tmp` is tmpfs, every box daemon appends to this file from boot, and an idle box with no
    /// host is precisely where it would otherwise grow unwatched.
    fn log_tick(&mut self, now: Instant) {
        let every = if self.log.enabled { LOG_TICK } else { LOG_IDLE_TICK };
        if let Some(prev) = self.log.last_check {
            if now.duration_since(prev) < every {
                return;
            }
        }
        self.log.last_check = Some(now);
        if self.log.enabled {
            self.log_stream();
            self.log_flush();
        } else {
            self.log_rotate_idle();
        }
    }

    /// One streaming pass over every source, then the cap check on the staged one.
    ///
    /// The [`LOG_READ_CHUNK`] budget is shared: pass one gives each source an equal share in
    /// rotating order so a chatty file cannot starve the rest, pass two hands whatever is left to
    /// whoever still has data, so a single active source still gets the whole budget (which is what
    /// makes the enable-time backfill of a 256 KB `box.log` take seconds rather than minutes).
    fn log_stream(&mut self) {
        let n = self.log.srcs.len();
        if n == 0 {
            return;
        }
        let start = self.log.rr % n;
        self.log.rr = self.log.rr.wrapping_add(1);
        self.log_check_identity(start);
        let mut buf = vec![0u8; LOG_READ_CHUNK];
        let mut budget = LOG_READ_CHUNK;
        let mut at_eof = 0u32; // bit per source: read less than asked, so it has nothing more now
        debug_assert!(n <= 32, "at_eof is a u32 bitmask over the source table");
        for share in [LOG_READ_CHUNK.div_ceil(n), LOG_READ_CHUNK] {
            for k in 0..n {
                if budget == 0 {
                    break;
                }
                let i = (start + k) % n;
                if at_eof & (1 << i) != 0 {
                    continue;
                }
                let want = budget.min(share);
                let got = self.log_read_source(i, &mut buf[..want]);
                if got < want {
                    at_eof |= 1 << i;
                }
                budget -= got;
            }
        }
        self.log_enforce_cap();
    }

    /// Read at most `buf.len()` bytes from source `i` and turn the complete lines into entries.
    /// Returns the bytes read (0 on EOF, an absent file, or any error — never blocks, never fails).
    fn log_read_source(&mut self, i: usize, buf: &mut [u8]) -> usize {
        let (id, path) = (self.log.srcs[i].id, self.log.srcs[i].path);
        if self.log.srcs[i].fd.is_none() {
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::fs::OpenOptionsExt;
            let mut o = OpenOptions::new();
            o.read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
            // Write access on the staged source only, and only so the cap can ftruncate this fd.
            // A tail-only source is opened read-only so a bug here CANNOT touch a file the
            // supervisor parses.
            if id == p::LOG_SRC_BOX {
                o.write(true);
            }
            match o.open(path) {
                Ok(f) => {
                    let md = f.metadata().ok();
                    self.log.srcs[i].ino = md.as_ref().map(|m| m.ino()).unwrap_or(0);
                    // Whatever is already in the file at open time is history, not something
                    // that happens while this pass streams it — see `backfill_until` above.
                    self.log.srcs[i].backfill_until = md.as_ref().map(|m| m.len()).unwrap_or(0);
                    self.log.srcs[i].fd = Some(f);
                    self.log.srcs[i].off = 0;
                }
                // Absent until its daemon runs — normal, and polled for. Reported once, not per tick.
                Err(e) => {
                    self.log_err(i, &format!("open {path}: {e}"));
                    return 0;
                }
            }
        }
        let size = match self.log.srcs[i].fd.as_ref().map(|f| f.metadata()) {
            Some(Ok(m)) => m.len(),
            Some(Err(e)) => {
                self.log.srcs[i].fd = None;
                self.log_err(i, &format!("stat {path}: {e}"));
                return 0;
            }
            None => return 0,
        };
        if size < self.log.srcs[i].off {
            // Shrank under us — `bound_logs` rewrites these files in place, and the staged one can
            // be truncated by anything. Restart at 0 rather than seek past EOF and then silently
            // stream nothing for the rest of the session.
            self.log_restart_source(i, "truncated externally");
        }
        let got = {
            use std::io::{Seek, SeekFrom};
            let off = self.log.srcs[i].off;
            let Some(f) = self.log.srcs[i].fd.as_mut() else { return 0 };
            match f.seek(SeekFrom::Start(off)).and_then(|_| f.read(buf)) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
                Err(e) => {
                    self.log.srcs[i].fd = None; // reopen next tick
                    self.log_err(i, &format!("read {path}: {e}"));
                    return 0;
                }
            }
        };
        let start_off = self.log.srcs[i].off;
        let backfill_until = self.log.srcs[i].backfill_until;
        self.log.srcs[i].off += got as u64;
        self.log.srcs[i].err_logged = false;
        let read_ms = now_unix_ms();
        {
            // Disjoint field borrows: the splitter owns the carry, the closure owns the output.
            let LogTail { srcs, pending, seq, .. } = &mut self.log;
            let s = &mut srcs[i];
            split_log_lines(
                &buf[..got],
                start_off,
                &mut s.partial,
                &mut s.partial_clipped,
                |line, truncated, end_off| {
                    let mut flags = if truncated { p::LOG_F_TRUNCATED } else { 0 };
                    // History streamed in by this pass, not something that happened live — a
                    // stamped line still gets this: backfill/live is about WHEN it was read, not
                    // who owns the timestamp.
                    if end_off <= backfill_until {
                        flags |= p::LOG_F_BACKFILL;
                    }
                    // `@<unix_ms> ` write-time stamp (docs/carplay/01_OCBM_PROTOCOL.md CH_LOG):
                    // use the writer's own clock instead of read time when present.
                    let (ms, text) = match parse_log_stamp(line) {
                        Some((stamp, rest)) => (stamp, rest),
                        None => (read_ms, line),
                    };
                    p::encode_log_entry(pending, id, flags, *seq, ms, text);
                    *seq = seq.wrapping_add(1);
                },
            );
        }
        got
    }

    /// One path `stat` per tick, rotating: has the file behind this source's fd been REPLACED
    /// (unlinked and recreated) rather than truncated in place? An open fd keeps the old inode
    /// alive, so without this the source would read EOF forever against a live new file. Done for
    /// one source per tick rather than all of them — 11 extra stats on every 250 ms tick would be a
    /// syscall tax on the A/V path for a condition that changes at most once per session.
    fn log_check_identity(&mut self, i: usize) {
        use std::os::unix::fs::MetadataExt;
        // `ino == 0` means the fstat at open failed, so there is nothing to compare against and a
        // check would restart the source on every tick forever.
        if self.log.srcs[i].fd.is_none() || self.log.srcs[i].ino == 0 {
            return;
        }
        let path = self.log.srcs[i].path;
        match std::fs::metadata(path) {
            Ok(m) if m.ino() == self.log.srcs[i].ino => {}
            // Replaced, or reaped and not back yet: let go of the stale inode and restart at 0. A
            // still-absent file just reopens (and fails, silently) on the next tick.
            _ => {
                self.log.srcs[i].fd = None;
                self.log.srcs[i].ino = 0;
                self.log_restart_source(i, "replaced or reaped");
            }
        }
    }

    /// Restart a source at offset 0, telling the host why so a discontinuity is never silent.
    ///
    /// Deliberately leaves `fd`/`ino` alone: the in-place-truncation caller still holds the right
    /// inode, and clearing `ino` there would make the next identity check read the file as replaced
    /// and restart it again, note and all, forever.
    fn log_restart_source(&mut self, i: usize, why: &str) {
        let id = {
            let s = &mut self.log.srcs[i];
            s.partial_clipped = false;
            if s.off == 0 && s.partial.is_empty() {
                return; // nothing had been streamed from it; no discontinuity to explain
            }
            s.off = 0;
            // The truncated-externally caller leaves `fd` open (see `log_read_source`), so
            // whatever is at the front of the file right now is history again — re-stamp it,
            // same as a fresh open. Absent fd (the replaced/reaped caller already cleared it)
            // just leaves the value for the next open to set.
            s.backfill_until = s.fd.as_ref().and_then(|f| f.metadata().ok()).map(|m| m.len()).unwrap_or(0);
            s.partial = Vec::new();
            s.id
        };
        self.log_internal(&format!("{} {why} — restarting from offset 0", p::log_source_name(id)));
    }

    /// Enforce the cap on the STAGED source only. The tail-only sources belong to the supervisor
    /// (`bound_logs` caps them and other processes parse them), so the tailer never truncates them
    /// — doing so would race a `grep` the session lifecycle depends on.
    ///
    /// Rotate only once everything visible has been emitted, so a rotation never eats un-streamed
    /// lines. `runaway` is the escape hatch: a writer sustaining more than the read budget would
    /// keep `off` behind `size` forever, and an unbounded tmpfs file is worse than a reported gap.
    /// Bytes appended between this decision and the `ftruncate` are lost either way — there is no
    /// truncate-if-unchanged syscall, and the window is microseconds against an over-cap file.
    fn log_enforce_cap(&mut self) {
        let Some(i) = self.log.srcs.iter().position(|s| s.id == p::LOG_SRC_BOX) else {
            return;
        };
        let cap = self.log.cap_bytes();
        let size = match self.log.srcs[i].fd.as_ref().map(|f| f.metadata()) {
            Some(Ok(m)) => m.len(),
            _ => return,
        };
        let off = self.log.srcs[i].off;
        if size <= cap || (off < size && size <= cap.saturating_mul(4)) {
            return;
        }
        let unstreamed = size.saturating_sub(off);
        let Some(f) = self.log.srcs[i].fd.as_ref() else { return };
        // O_APPEND writers are unaffected: the kernel recomputes their offset per write, so they
        // keep appending at the (now zero) end instead of leaving a hole full of NULs.
        if unsafe { libc::ftruncate(f.as_raw_fd(), 0) } < 0 {
            let e = std::io::Error::last_os_error();
            return self.log_err(i, &format!("ftruncate {LOG_FILE}: {e}"));
        }
        self.log.srcs[i].off = 0;
        // The file is empty now — nothing is backfill against a fresh 0-byte start, and a stale
        // (pre-rotation) value here would wrongly flag freshly-appended live lines as backfill
        // until `off` grew back past it.
        self.log.srcs[i].backfill_until = 0;
        self.log.srcs[i].partial = Vec::new();
        self.log.srcs[i].partial_clipped = false;
        self.log_internal(&format!("rotated {size} bytes at cap {cap} ({unstreamed} not streamed)"));
    }

    /// CAP, not-streaming arm: nobody is reading the file, so rotate it and leave one marker line
    /// behind saying what was lost. Written with `O_APPEND` like every other writer to this file.
    fn log_rotate_idle(&mut self) {
        for s in self.log.srcs.iter_mut() {
            s.fd = None; // nothing to hold open while disabled
        }
        let Ok(md) = std::fs::metadata(LOG_FILE) else {
            return; // not created yet — normal early in boot
        };
        if md.len() <= self.log.cap_bytes() {
            return;
        }
        let size = md.len();
        let Some(i) = self.log.srcs.iter().position(|s| s.id == p::LOG_SRC_BOX) else {
            return;
        };
        match OpenOptions::new().append(true).open(LOG_FILE) {
            Ok(mut f) => {
                if unsafe { libc::ftruncate(f.as_raw_fd(), 0) } < 0 {
                    let e = std::io::Error::last_os_error();
                    return self.log_err(i, &format!("ftruncate {LOG_FILE}: {e}"));
                }
                let _ = writeln!(f, "[log] rotated {size} bytes (not streamed)");
                self.log.srcs[i].err_logged = false;
            }
            Err(e) => self.log_err(i, &format!("open {LOG_FILE} for rotate: {e}")),
        }
    }

    /// Queue a tailer-generated entry (`LOG_SRC_INTERNAL`) so a host never sees a discontinuity —
    /// a rotation or an external truncation — without being told what caused it.
    fn log_internal(&mut self, msg: &str) {
        let seq = self.log.seq;
        self.log.seq = seq.wrapping_add(1);
        let ms = now_unix_ms();
        p::encode_log_entry(&mut self.log.pending, p::LOG_SRC_INTERNAL, 0, seq, ms, msg.as_bytes());
    }

    /// Report a source's I/O failure ONCE per failure run — see [`LogSource::err_logged`].
    fn log_err(&mut self, i: usize, what: &str) {
        if !self.log.srcs[i].err_logged {
            self.log.srcs[i].err_logged = true;
            eprintln!("[ocbmd] log tailer: {what}");
        }
    }

    /// Pack pending entries into CH_LOG frames (≤ `LOG_MAX_FRAME` of payload each), then enforce
    /// [`LOG_QUEUE_CAP`] by dropping the OLDEST entries still pending.
    ///
    /// Oldest-first because the newest lines are the ones describing whatever is going wrong now;
    /// and the count is folded forward through the drop report itself, so dropping a report never
    /// loses the lines it stood for.
    fn log_flush(&mut self) {
        // Drop reports describe the gap the host is about to see, so they ride the FRONT of the
        // next frame rather than turning up after the lines that followed the gap. One per source
        // with a nonzero count: which file lost lines is the whole point of the report.
        let mut head = Vec::new();
        let ms = now_unix_ms();
        for k in 0..self.log.srcs.len() {
            let n = std::mem::take(&mut self.log.srcs[k].dropped);
            if n > 0 {
                let (id, seq) = (self.log.srcs[k].id, self.log.seq);
                self.log.seq = seq.wrapping_add(1);
                p::encode_log_entry(&mut head, id, p::LOG_F_DROPPED, seq, ms, &n.to_le_bytes());
            }
        }
        let n = std::mem::take(&mut self.log.dropped_internal);
        if n > 0 {
            let seq = self.log.seq;
            self.log.seq = seq.wrapping_add(1);
            p::encode_log_entry(&mut head, p::LOG_SRC_INTERNAL, p::LOG_F_DROPPED, seq, ms, &n.to_le_bytes());
        }
        if !head.is_empty() {
            head.append(&mut self.log.pending);
            self.log.pending = head;
        }
        let mut sent = 0;
        while sent < self.log.pending.len() {
            let mut end = sent;
            while let Some((_, n)) = p::decode_log_entry(&self.log.pending[end..]) {
                if end + n - sent > p::LOG_MAX_FRAME {
                    break;
                }
                end += n;
            }
            if end == sent {
                // Unreachable: an entry is at most LOG_ENTRY_HDR + LOG_MAX_LINE, well under
                // LOG_MAX_FRAME. Reached only if `pending` were corrupt — drop it rather than spin.
                self.log.pending.clear();
                break;
            }
            if self.out_log.len() + p::HDR_LEN + (end - sent) > LOG_QUEUE_CAP {
                break; // no room; the rest stays pending and faces the oldest-drop below
            }
            let payload = self.log.pending[sent..end].to_vec();
            self.send(p::CH_LOG, p::F_SOM | p::F_EOM, &payload);
            sent = end;
        }
        self.log.pending.drain(..sent);
        while self.log.pending.len() + self.out_log.len() > LOG_QUEUE_CAP {
            let Some((e, n)) = p::decode_log_entry(&self.log.pending) else {
                self.log.pending.clear();
                break;
            };
            let (src, lost) = (e.source, e.dropped_count().unwrap_or(1));
            self.log_drop(src, lost);
            self.log.pending.drain(..n);
        }
    }

    /// Attribute `n` lost lines to source `src`. An id with no source (the tailer's own notes, or
    /// anything unrecognised) folds into the internal bucket rather than being silently discarded —
    /// a count that goes missing is exactly what a drop report exists to prevent.
    fn log_drop(&mut self, src: u8, n: u32) {
        match self.log.srcs.iter_mut().find(|s| s.id == src) {
            Some(s) => s.dropped = s.dropped.saturating_add(n),
            None => self.log.dropped_internal = self.log.dropped_internal.saturating_add(n),
        }
    }

    /// Return the tailer to its default OFF state. Per-session, exactly like the cfg and the relay
    /// seams: buffered lines are addressed to a host that is no longer there, and a host that comes
    /// back re-arms with its own `CT_LOG_CTL` (and gets the stream from offset 0 again).
    fn log_reset(&mut self) {
        self.log.enabled = false;
        self.log.pending = Vec::new();
        self.log.dropped_internal = 0;
        for s in self.log.srcs.iter_mut() {
            s.reset();
        }
    }

    /// Mirror the box's single-owner arbitration flag (`/tmp/projection_owner`) to the host as
    /// `CT_PROJ_MODE` on each change: the box telling the app WHICH CarPlay transport it armed.
    ///
    /// Reads through [`box_common::flags::owner`], so the legacy `carplay_transport` fallback and
    /// the token spellings stay defined in ONE place shared with the shell supervisor. Same discipline as [`Self::bt_phase_tick`]: changes only, throttled once
    /// latched (the flag changes on arm/teardown, not during A/V).
    fn proj_mode_tick(&mut self, now_t: std::time::Instant) {
        if !self.subscribed {
            return;
        }
        if self.proj_mode.is_some() {
            if let Some(prev) = self.last_proj_mode_check {
                if now_t.duration_since(prev) < Duration::from_millis(500) {
                    return;
                }
            }
        }
        self.last_proj_mode_check = Some(now_t);
        // Absent/garbled flag => None => PM_NONE (idle). `owner()` already treats an unknown token
        // as None, so a torn read degrades to "idle", never to a wrong transport.
        let now = box_common::flags::owner().wire_code();
        if Some(now) != self.proj_mode {
            let replay = self.proj_mode.is_none();
            self.proj_mode = Some(now);
            self.send(p::CH_CTRL, mirror_flags(replay), &[p::CT_PROJ_MODE, now]);
            eprintln!("[ocbmd] projection mode -> host: {now}");
        }
        // M2's attach signal (notes/carlink.md 9): right after the replay, the running mode once more, live.
        if std::mem::take(&mut self.attach_live) && self.proj_mode.is_some_and(|m| m != p::PM_NONE) {
            self.send(p::CH_CTRL, mirror_flags(false), &[p::CT_PROJ_MODE, now]);
            eprintln!("[ocbmd] projection mode -> host: {now} (live: the attached host's session is running)");
        }
    }

    /// Mirror the supervisor's `/tmp/phone_present` flag to the host as a session event on each
    /// transition (2026-07-12): the app shows a TRUTHFUL "waiting for phone" the moment the box
    /// knows, instead of a fixed 20 s no-A/V watchdog. `phone_state` is None until the first read
    /// after SUBSCRIBE, so a freshly-(re)subscribed host always learns the current state once.
    fn phone_tick(&mut self, now_t: Instant) {
        if !self.subscribed {
            return;
        }
        // Throttle the flag stat (#673): presence_tick runs on EVERY poll wake — thousands/sec during
        // 4K A/V — but /tmp/phone_present only changes on a physical plug/unplug. Re-read at most ~2/s
        // so the hot A/V loop isn't burning thousands of pointless syscalls. Exception: the FIRST read
        // after SUBSCRIBE (which resets `last_phone_check`) is immediate, so the host learns the
        // current state without a half-second lag. Keying the throttle off `last_phone_check` rather
        // than `phone_state` matters: until the supervisor writes the flag every read fails and
        // latches no state, so a `phone_state.is_some()` guard would leave this unthrottled for the
        // whole session on any box where the flag is never written.
        if let Some(prev) = self.last_phone_check {
            if now_t.duration_since(prev) < Duration::from_millis(500) {
                return;
            }
        }
        self.last_phone_check = Some(now_t);
        let now = match std::fs::read_to_string(PHONE_PRESENT_FLAG) {
            Ok(s) => match s.trim() {
                "1" => Some(true),
                "0" => Some(false),
                _ => return, // partial/garbled write — keep last state
            },
            Err(_) => return, // supervisor hasn't evaluated yet — unknown, say nothing
        };
        if now != self.phone_state {
            let replay = self.phone_state.is_none();
            self.phone_state = now;
            let present = now == Some(true);
            let sev = if present {
                p::SEV_PHONE_PRESENT
            } else {
                p::SEV_PHONE_ABSENT
            };
            self.send(p::CH_CTRL, mirror_flags(replay), &[p::CT_SESSION_EVENT, sev]);
            eprintln!(
                "[ocbmd] session: phone {}",
                if present {
                    "PRESENT on bus"
                } else {
                    "ABSENT — waiting for plug"
                }
            );
        }
    }

    fn start_console(&mut self) {
        if self.ptm.is_some() {
            return;
        }
        let master;
        unsafe {
            let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            if m < 0 {
                return;
            }
            if libc::grantpt(m) != 0 || libc::unlockpt(m) != 0 {
                libc::close(m);
                return;
            }
            let sn = libc::ptsname(m);
            if sn.is_null() {
                libc::close(m);
                return;
            }
            let slave = CStr::from_ptr(sn).to_owned();
            let pid = libc::fork();
            if pid < 0 {
                libc::close(m);
                return;
            }
            if pid == 0 {
                libc::close(m);
                libc::setsid();
                let s = libc::open(slave.as_ptr(), libc::O_RDWR);
                if s < 0 {
                    libc::_exit(127);
                }
                libc::ioctl(s, libc::TIOCSCTTY as _, 0);
                libc::dup2(s, 0);
                libc::dup2(s, 1);
                libc::dup2(s, 2);
                if s > 2 {
                    libc::close(s);
                }
                let argv = [c"/bin/sh".as_ptr(), c"-l".as_ptr(), std::ptr::null()];
                libc::execv(argv[0], argv.as_ptr());
                libc::_exit(127);
            }
            // Non-blocking master (audit #5): a CH_CONSOLE input write with a full slave line-discipline
            // buffer must NOT block the single-threaded poll loop. With O_NONBLOCK the write returns
            // WouldBlock (overflow dropped) instead of stalling A/V/heartbeat; the Pty read path below is
            // made WouldBlock-aware so a spurious wake can't be mistaken for EOF and drop the console.
            let mfl = libc::fcntl(m, libc::F_GETFL);
            libc::fcntl(m, libc::F_SETFL, mfl | libc::O_NONBLOCK);
            master = m;
        }
        self.ptm = Some(unsafe { File::from_raw_fd(master) });
        self.send(
            p::CH_CONSOLE,
            p::F_SOM | p::F_EOM,
            b"[ocbmd] CONSOLE attached (root)\r\n",
        );
    }

    /// Relay a CH_INPUT sub-frame (one HID event, e.g. INPUT_TOUCH) to carplayd's local ingest,
    /// length-prefixed (`[len u16 LE][payload]`) so carplayd frames it back out of the TCP stream.
    /// Lazy-connects; drops the socket on ANY failed/incomplete send so the next event reconnects with
    /// clean framing. The `:9110` seam has no magic and no resync, and `write_all` on a non-blocking
    /// socket can put a PARTIAL frame on the wire before surfacing WouldBlock (Linux `send()` accepts
    /// 1..N bytes when only a prefix fits) — keeping the socket after any error risks permanently
    /// desyncing carplayd's framing. A dropped event is harmless (a lost MOVE; DOWN/UP are rare).
    fn forward_input(&mut self, pl: &[u8]) {
        if pl.is_empty() || pl.len() > u16::MAX as usize {
            self.input_dropped = self.input_dropped.wrapping_add(1);
            eprintln!(
                "[ocbmd] input: dropped bad-size event ({} B; {} dropped total)",
                pl.len(),
                self.input_dropped
            );
            return;
        }
        if self.input_sock.is_none() {
            // Bounded, non-blocking connect (#834/#846): a plain blocking connect to a dead/slow
            // carplayd would wedge the whole poll loop. connect_seam also sets the socket non-blocking,
            // which is what the "non-blocking connect+write" contract above always ASSUMED but the old
            // `TcpStream::connect` never actually did.
            match connect_seam(INPUT_INGEST_ADDR, Duration::from_millis(500)) {
                Some(s) => {
                    let _ = s.set_nodelay(true); // low-latency input: don't Nagle-coalesce tiny reports
                    self.input_sock = Some(s);
                    eprintln!("[ocbmd] input: connected to carplayd {INPUT_INGEST_ADDR}");
                }
                None => {
                    // carplayd not listening (idle / no session) — drop the event. Log throttled
                    // (first + every 60th) so a session-less input burst can't flood the log.
                    self.input_dropped = self.input_dropped.wrapping_add(1);
                    if self.input_dropped == 1 || self.input_dropped.is_multiple_of(60) {
                        eprintln!(
                            "[ocbmd] input: carplayd not listening — event dropped ({} dropped total)",
                            self.input_dropped
                        );
                    }
                    return;
                }
            }
        }
        let mut buf = Vec::with_capacity(2 + pl.len());
        buf.extend_from_slice(&(pl.len() as u16).to_le_bytes());
        buf.extend_from_slice(pl);
        match self.input_sock.as_mut().map(|s| s.write_all(&buf)) {
            Some(Ok(())) => {
                self.input_fwd = self.input_fwd.wrapping_add(1);
                if self.input_fwd == 1 || self.input_fwd.is_multiple_of(60) {
                    eprintln!("[ocbmd] input: forwarded {} events", self.input_fwd);
                }
            }
            // ANY incomplete send is seam death — including WouldBlock, which `write_all` can surface
            // AFTER a partial prefix already hit the wire. There is no resync on this framing, so the
            // only safe recovery is a fresh connection (mirrors forward_mic).
            Some(Err(e)) => {
                self.input_dropped = self.input_dropped.wrapping_add(1);
                eprintln!(
                    "[ocbmd] input: relay write failed ({e}; {} B) — dropping socket to resync framing ({} dropped total)",
                    buf.len(),
                    self.input_dropped
                );
                self.input_sock = None; // reconnect on the next event with clean framing
            }
            None => {} // unreachable: the connect above either succeeded or returned
        }
    }

    /// Relay one CH_MIC payload (host mic PCM, S16LE) to carplayd's mic-uplink seam as a length-framed
    /// `mic <len>\n<pcm>` line. Lazy-connects (non-blocking + nodelay so the poll loop never stalls and
    /// tiny 20 ms chunks aren't Nagle-coalesced). A short/errored write drops the socket so the next
    /// chunk reconnects with clean framing — a dropped mic frame is an imperceptible glitch, and never
    /// wedges the daemon. carplayd not listening (idle / no session) → nothing to do.
    /// Ensure the mic seam to carplayd is connected (best-effort, idempotent). Established EAGERLY —
    /// not just when mic PCM flows — because the `uplink on/off` GATE travels back over this same seam,
    /// and the app only starts capturing (i.e. only produces mic PCM) AFTER it receives the gate. A
    /// data-triggered connect would therefore deadlock: no connection → gate never delivered → no capture
    /// → no data → no connection. A refused connect (carplayd idle / no session) is cheap on localhost.
    fn ensure_mic_seam(&mut self) {
        if self.mic_sock.is_some() {
            return;
        }
        // Bounded connect (#846): connect_seam sets a deadline AND non-blocking, so a dead/slow carplayd
        // can't stall the poll loop during bring-up (the old blocking connect could). Readable in the
        // poll loop; writes stay best-effort.
        if let Some(s) = connect_seam(MIC_INGEST_ADDR, Duration::from_millis(500)) {
            let _ = s.set_nodelay(true);
            self.mic_sock = Some(s);
            self.mic_rx.clear();
            eprintln!("[ocbmd] mic: connected to carplayd {MIC_INGEST_ADDR} (back-channel armed)");
        }
    }

    fn forward_mic(&mut self, pl: &[u8]) {
        if pl.is_empty() || pl.len() > (1 << 20) {
            return; // matches the receiver's mic-line cap (1 MiB); a bogus huge frame is dropped
        }
        self.ensure_mic_seam();
        if self.mic_sock.is_none() {
            return; // carplayd not listening (idle / no session) — nothing to do
        }
        let mut buf = Vec::with_capacity(16 + pl.len());
        buf.extend_from_slice(format!("mic {}\n", pl.len()).as_bytes());
        buf.extend_from_slice(pl);
        let ok = self
            .mic_sock
            .as_mut()
            .is_some_and(|s| s.write_all(&buf).is_ok());
        if !ok {
            self.drop_mic_seam("relay write failed — dropping socket, will reconnect");
        } else {
            self.mic_fwd = self.mic_fwd.wrapping_add(1);
            if self.mic_fwd == 1 || self.mic_fwd.is_multiple_of(200) {
                eprintln!(
                    "[ocbmd] mic: forwarded {} PCM chunks ({} B last)",
                    self.mic_fwd,
                    pl.len()
                );
            }
        }
    }

    /// CH_CTRL CT_UPLINK off to the host and clear the gate flag. Shared by the parsed `uplink off`
    /// line and the synthesized OFF on seam loss.
    ///
    /// SEVEN bytes, deliberately unchanged when the ON form grew a codec byte: OFF carries no format
    /// to describe, and it is the one edge an older host must never fail to parse — a missed OFF
    /// leaves a phone-facing microphone capturing after the call ended.
    fn send_uplink_off(&mut self) {
        self.send(
            p::CH_CTRL,
            p::F_SOM | p::F_EOM,
            &[p::CT_UPLINK, 0, 0, 0, 0, 0, 0],
        );
        self.mic_uplink_on = false;
    }

    /// Close the keyed A/V producers (main and cluster video, media and voice audio) so carplayd
    /// reconnects each one. A reconnecting seam writer re-sends its `SEAM_KEY` (audio its `SEAM_FORMAT`
    /// too), and a video one asks the phone for a keyframe (receiver `session.rs`); the first frame of
    /// each new connection carries `F_NEW_SOURCE`. The metadata seam carries no key and stays. Returns
    /// how many were closed. Run between dispatch passes only (see `rekey_av`).
    fn rekey_av_seams(&mut self) -> usize {
        const KEYED: [u16; 4] = [p::CH_VIDEO, p::CH_ALT_VIDEO, p::CH_MEDIA_AUDIO, p::CH_ALT_AUDIO];
        let before = self.av_conns.len();
        self.av_conns.retain(|(_, ch, _)| !KEYED.contains(ch));
        let closed = before - self.av_conns.len();
        eprintln!(
            "[ocbmd] session: the same host re-attached over a live session — closed {closed} keyed A/V seam(s); \
             carplayd reconnects them with fresh keys and a keyframe"
        );
        closed
    }

    /// One chunk of the metadata seam for the host. Wi-Fi mode: kept as it passes (meta.rs), and a replay that waited
    /// for the record under way goes in at the record's end, between the chunk's two parts.
    fn metadata_chunk(&mut self, fl: u8, b: &[u8]) {
        let (mut fl, mut b) = (fl, b);
        if self.wifi.on {
            if let Some((cut, why)) = self.meta_keep.feed(b) {
                if cut > 0 {
                    self.send(p::CH_METADATA, fl, &b[..cut]);
                    fl = p::F_SOM | p::F_EOM;
                }
                self.meta_replay(why);
                b = &b[cut..];
                let _ = self.meta_keep.feed(b);
            }
        }
        if !b.is_empty() {
            self.send(p::CH_METADATA, fl, b);
        }
    }

    /// A host SUBSCRIBEd over a session already running, in Wi-Fi mode: hand it what the phone said on the metadata
    /// seam before it came, after the SUBSCRIBE that armed its lanes. Now if the seam is between records; else at the
    /// end of the one under way ([`Daemon::metadata_chunk`]), since the host reads the channel as one stream.
    fn meta_attach(&mut self, why: &'static str) {
        if !self.wifi.on {
            return;
        }
        if self.meta_keep.at_boundary() {
            self.meta_replay(why);
        } else {
            self.meta_keep.defer(why);
            eprintln!("[ocbmd] session: {why}: the session's metadata goes at the end of the record under way");
        }
    }

    /// The kept records on CH_METADATA, as the seam's own bytes.
    fn meta_replay(&mut self, why: &str) {
        let bytes = self.meta_keep.replay();
        if bytes.is_empty() {
            eprintln!("[ocbmd] session: {why}: no metadata of the session's kept to replay");
            return;
        }
        for chunk in bytes.chunks(p::MAX_PAYLOAD) {
            self.send(p::CH_METADATA, p::F_SOM | p::F_EOM, chunk);
        }
        let (n, kinds) = (bytes.len(), self.meta_keep.kinds());
        eprintln!("[ocbmd] session: {why}: the session's metadata replayed ({n} B: {kinds})");
    }

    /// Forget the mic seam socket (`ensure_mic_seam` reconnects on the next tick) and, if the host was
    /// gated ON through this seam, gate it OFF now. The seam's owner (carplayd, per session)
    /// sends `uplink off` and closes; if our next PCM
    /// write to the closing peer fails first, that line is never drained — so the drop itself is the
    /// OFF edge. The box does not interpret the audio; it only closes the gate it opened.
    fn drop_mic_seam(&mut self, why: &str) {
        self.mic_sock = None;
        self.mic_rx.clear();
        if self.mic_uplink_on {
            self.send_uplink_off();
            eprintln!("[ocbmd] mic: seam dropped while uplink ON ({why}) — gated host OFF");
        } else {
            eprintln!("[ocbmd] mic: {why}");
        }
    }

    /// Drain the mic seam's readable back-channel (`uplink on <rate> <ch>` / `uplink off`, newline-framed)
    /// and re-emit each transition to the host as CH_CTRL CT_UPLINK so the app starts/stops mic capture on
    /// the real type-100 `input` SETUP edge. Called from the poll loop on a Mic POLLIN. A read EOF/error
    /// drops the socket (carplayd is per-session; it reconnects on the next CH_MIC chunk).
    fn drain_mic_backchannel(&mut self) {
        let mut tmp = [0u8; 512];
        let n = match self.mic_sock.as_mut() {
            Some(s) => match s.read(&mut tmp) {
                Ok(0) => {
                    self.drop_mic_seam("peer closed the seam");
                    return;
                }
                Ok(n) => n,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(e) => {
                    self.drop_mic_seam(&format!("read error ({e})"));
                    return;
                }
            },
            None => return,
        };
        self.mic_rx.extend_from_slice(&tmp[..n]);
        // Cap the partial-line buffer so a peer that never sends a newline can't grow it unbounded.
        if self.mic_rx.len() > 4096 {
            self.mic_rx.clear();
            return;
        }
        while let Some(nl) = self.mic_rx.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.mic_rx.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            self.on_mic_backchannel_line(line);
        }
    }

    /// One back-channel line. Split out of [`Self::drain_mic_backchannel`] so the ON/OFF wire form
    /// is testable without a socket — the payload the host sees is the whole contract here.
    fn on_mic_backchannel_line(&mut self, line: &str) {
        if let Some(rest) = line.strip_prefix("uplink on") {
            // `uplink on <rate> <ch>` — default 16 kHz mono if the fields are missing or garbled.
            // Anything after them is ignored: the box's uplink is always PCM, codec 0 (4, mSBC, was
            // btd's HFP wideband, retired in OCBM 1.0.5), and the byte stays on the wire for the hosts
            // that read it.
            let mut it = rest.split_whitespace();
            let rate: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(16000);
            let ch: u8 = it.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            let codec: u8 = 0;
            let mut pl = Vec::with_capacity(8);
            pl.push(p::CT_UPLINK);
            pl.push(1); // on
            pl.extend_from_slice(&rate.to_le_bytes());
            pl.push(ch);
            pl.push(codec);
            self.send(p::CH_CTRL, p::F_SOM | p::F_EOM, &pl);
            self.mic_uplink_on = true;
            eprintln!("[ocbmd] mic: uplink ON {rate}Hz {ch}ch codec {codec} -> host");
        } else if line == "uplink off" {
            self.send_uplink_off();
            eprintln!("[ocbmd] mic: uplink OFF -> host");
        }
    }

    fn send_file_ack(&mut self, status: u8, crc: u32, size: u32) {
        let mut pl = Vec::with_capacity(10);
        pl.push(p::FILE_ACK);
        pl.push(status);
        pl.extend_from_slice(&crc.to_le_bytes());
        pl.extend_from_slice(&size.to_le_bytes());
        self.send(p::CH_FILE, p::F_SOM | p::F_EOM, &pl);
    }

    /// OCBM_CH_FILE: PULL (box->host retrieval) is handled here — it must actively send many frames, so
    /// it can't fit the `on_frame → single ack` push state machine. Everything else drives that machine.
    fn handle_file(&mut self, pl: &[u8]) {
        if pl.first() == Some(&p::FILE_PULL) {
            let start = Instant::now();
            self.handle_file_pull(&pl[1..]);
            // A paced pull can block this single-threaded
            // dispatch for seconds while heartbeats sit unread — refresh `last_hb` so
            // `presence_tick` doesn't declare a live host gone right after a big pull.
            if start.elapsed() >= Duration::from_secs(1) && self.last_hb.is_some() {
                self.last_hb = Some(Instant::now());
            }
            return;
        }
        if let Some((status, crc, size)) = self.file.on_frame(pl) {
            self.send_file_ack(status, crc, size);
        }
    }

    /// CH_FILE PULL: stream the file at `path_bytes` back to the host as FILE_DATA sub-frames, then a
    /// terminal FILE_ACK carrying the end-to-end CRC-32 + size (the host verifies). Path is validated
    /// exactly like FILE_OPEN (absolute, no `..`) so a pull can't escape the rootfs. The read loop is
    /// PACED to the host's drain rate (a 256 KiB out_lo watermark): reading flash full-speed
    /// under USB contention repeatedly filled `out_lo` to its 1 MiB cap, whose clear-on-overflow lost a
    /// 1 MiB burst each time — a deterministic host-side CRC failure. A host that stops draining
    /// entirely is bounded by a deadline (abort, never a wedged dispatch loop).
    fn handle_file_pull(&mut self, path_bytes: &[u8]) {
        let path = match std::str::from_utf8(path_bytes) {
            Ok(s) if !s.is_empty() && !s.contains("..") && s.starts_with('/') => s.to_string(),
            _ => {
                self.send_file_ack(p::FILE_ERR_OPEN, 0, 0);
                return;
            }
        };
        // Refuse anything that is not a regular file BEFORE opening (audit #1). The old validation only
        // checked non-empty / no-".." / leading-'/', so a FILE_PULL of "/dev/zero" opened fine and the
        // read loop below never reached Ok(0) — the single-threaded poll loop spun forever (heartbeat,
        // A/V, CONSOLE and USB all frozen until the watchdog respawned us), and a FIFO path blocked even
        // earlier INSIDE File::open (O_RDONLY on a fifo with no writer). std::fs::metadata uses stat()
        // (no blocking open), so it is safe on fifos/devices, and is_file() rejects them. A size cap
        // bounds a pathological huge/sparse file so a single pull can't monopolize the poll loop.
        const MAX_PULL_BYTES: u64 = 32 * 1024 * 1024; // > any legit pull (binaries ~1.5M, logs, captures)
        match std::fs::metadata(&path) {
            Ok(m) if m.file_type().is_file() && m.len() <= MAX_PULL_BYTES => {}
            _ => {
                self.send_file_ack(p::FILE_ERR_OPEN, 0, 0);
                return;
            }
        }
        let mut f = match File::open(&path) {
            Ok(f) => f,
            Err(_) => {
                self.send_file_ack(p::FILE_ERR_NOFILE, 0, 0);
                return;
            }
        };
        let mut crc = p::CRC32_INIT;
        let mut size: u32 = 0;
        // One data opcode byte + chunk must fit a single OCBM payload (matches the push chunking).
        let mut buf = vec![0u8; p::MAX_PAYLOAD - 1];
        // Bound each paced wait: a host that STOPS draining must not wedge the single-threaded
        // dispatch loop forever. Per-chunk (not whole-pull) so a slow-but-live host is never cut off:
        // any host draining at all clears the 256 KiB watermark well inside 5 s, while a dead one
        // aborts fast — the host then sees a short stream → CRC mismatch → clean retry.
        const PULL_STALL_DEADLINE: Duration = Duration::from_secs(5);
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut d = Vec::with_capacity(1 + n);
                    d.push(p::FILE_DATA);
                    d.extend_from_slice(&buf[..n]);
                    self.send(p::CH_FILE, p::F_SOM | p::F_EOM, &d);
                    self.drain(); // flush this frame before reading the next (bounded out_lo)
                    // Pace the flash read to the host's drain rate (a 256 KiB watermark): without this, `out_lo` hits its 1 MiB cap under USB contention and the
                    // cap-clear loses a 1 MiB burst — a deterministic host-side CRC failure.
                    let stall = Instant::now();
                    while self.out_lo.len() > 262_144 {
                        let elapsed = stall.elapsed();
                        if elapsed >= PULL_STALL_DEADLINE {
                            eprintln!("[ocbmd] file pull of {path} aborted — host stopped draining");
                            self.send_file_ack(p::FILE_ERR_WRITE, 0, 0);
                            return;
                        }
                        // Wait for POLLOUT instead of busy-spinning drain() against EAGAIN.
                        self.wait_acc_writable(PULL_STALL_DEADLINE - elapsed);
                        self.drain();
                    }
                    crc = p::crc32_update(crc, &buf[..n]);
                    size = size.wrapping_add(n as u32);
                }
                Err(_) => {
                    self.send_file_ack(p::FILE_ERR_WRITE, 0, 0);
                    return;
                }
            }
        }
        self.send_file_ack(p::FILE_OK, p::crc32_final(crc), size);
    }

    /// CH_MGMT — the app's "CCPA" tab. GET_INFO returns a JSON snapshot; the action verbs execute + ACK.
    /// Deliberately dependency-free (hand-rolled JSON, direct /sys+/proc reads) to keep ocbmd lean.
    fn handle_mgmt(&mut self, pl: &[u8]) {
        let verb = match pl.first() {
            Some(v) => *v,
            None => return,
        };
        match verb {
            p::MGMT_GET_INFO => {
                let json = self.box_info_json();
                let mut out = Vec::with_capacity(1 + json.len());
                out.push(p::MGMT_INFO);
                out.extend_from_slice(json.as_bytes());
                self.send(p::CH_MGMT, p::F_SOM | p::F_EOM, &out);
            }
            p::MGMT_REBOOT => {
                self.mgmt_ack(verb, 0);
                self.drain(); // flush the ack to the host before the box goes down
                let _ = std::process::Command::new("sh")
                    .args(["-c", "sleep 1; sync; reboot"]) // delay so the ack reaches the app
                    .spawn();
            }
            p::MGMT_ENTER_NCM => {
                // Arm the persistent NCM flag BEFORE acking so a host that sees status 0 knows the
                // next boot IS NCM even if the reboot spawn below were to fail. Sticky: the operator
                // returns the box over ssh (`rm /script/ncm_only; reboot`). Same file effects as
                // `tools/ocbm_install.sh revert`.
                let armed = std::fs::write("/script/ncm_only", b"").is_ok();
                let _ = std::fs::remove_file("/script/ocbm_trial");
                eprintln!("[ocbmd] mgmt: ENTER_NCM requested by host — flag armed={armed}; rebooting into NCM");
                self.mgmt_ack(verb, if armed { 0 } else { 1 });
                self.drain();
                if armed {
                    let _ = std::process::Command::new("sh")
                        .args(["-c", "sleep 1; sync; reboot"])
                        .spawn();
                }
            }
            p::MGMT_FORGET_ALL => {
                let existed = std::path::Path::new(BT_LINK_KEY_STORE).exists();
                let ok = !existed || std::fs::remove_file(BT_LINK_KEY_STORE).is_ok();
                forget_airplay_peers();
                request_wireless_restart(); // reload with empty keys → controller's bonds cleared
                self.mgmt_ack(verb, u8::from(!ok));
            }
            p::MGMT_FORGET_DEVICE => {
                let mac = std::str::from_utf8(&pl[1..]).unwrap_or("").trim();
                let ok = forget_device(mac);
                self.mgmt_ack(verb, u8::from(!ok));
            }
            p::MGMT_RESTART_WIRELESS => {
                request_wireless_restart();
                self.mgmt_ack(verb, 0);
            }
            p::MGMT_SET_POLICY => {
                let body = std::str::from_utf8(&pl[1..]).unwrap_or("");
                let ok = match policy_request(body) {
                    Some(line) => btd_round_trip(&line),
                    None => {
                        eprintln!("[ocbmd] device policy: refused a malformed MGMT_SET_POLICY body ({} B)", body.len());
                        false
                    }
                };
                self.mgmt_ack(verb, u8::from(!ok));
            }
            // "Add phone" (security plan H1): relayed to btd, whose SSP agent applies it.
            p::MGMT_PAIR_WINDOW => {
                let ok = match pair_window_request(&pl[1..]) {
                    Some(line) => btd_round_trip(&line),
                    None => {
                        eprintln!("[ocbmd] pairing window: refused a MGMT_PAIR_WINDOW of {} B (want 2)", pl.len() - 1);
                        false
                    }
                };
                self.mgmt_ack(verb, u8::from(!ok));
            }
            p::MGMT_CONNECT_DEVICE => {
                let mac = std::str::from_utf8(&pl[1..]).unwrap_or("");
                let ok = match connect_request(mac) {
                    Some(line) => btd_round_trip(&line),
                    None => {
                        eprintln!("[ocbmd] device policy: refused MGMT_CONNECT_DEVICE for {mac:?} (not a MAC)");
                        false
                    }
                };
                self.mgmt_ack(verb, u8::from(!ok));
            }
            p::MGMT_SWITCH_DEVICE => {
                let mac = std::str::from_utf8(&pl[1..]).unwrap_or("");
                let ok = match switch_request(mac) {
                    Some(line) => btd_round_trip(&line),
                    None => {
                        eprintln!("[ocbmd] device policy: refused MGMT_SWITCH_DEVICE for {mac:?} (not a MAC)");
                        false
                    }
                };
                self.mgmt_ack(verb, u8::from(!ok));
            }
            // The one-file install (ccpa/installer/). Only an app that offers the way back confirms.
            p::MGMT_INSTALL_CONFIRM => {
                // A confirmed trial finishes when its session ends; an update in its trial settles first.
                let confirmed = if std::path::Path::new(UPDATE_PENDING).exists() {
                    Err("an update is in its trial".to_string())
                } else {
                    confirm_install(INSTALL_MODE_FILE)
                };
                let status = match confirmed {
                    Ok(true) => {
                        eprintln!("[ocbmd] install: trial CONFIRMED by the host app — stock goes when this session ends");
                        0
                    }
                    Ok(false) => 0,
                    Err(e) => {
                        eprintln!("[ocbmd] install: refused MGMT_INSTALL_CONFIRM ({e})");
                        1
                    }
                };
                self.mgmt_ack(verb, status);
            }
            p::MGMT_GO_STOCK => {
                let mode = install_mode(INSTALL_MODE_FILE);
                let ok = matches!(mode, "trial" | "confirmed") && std::path::Path::new(INSTALL_REVERT).exists();
                eprintln!("[ocbmd] install: host asked to go back to stock (mode {mode}) — {}", if ok { "going" } else { "refused" });
                self.mgmt_ack(verb, u8::from(!ok));
                self.drain(); // the ack must reach the app before the box restarts
                if ok {
                    let _ = std::process::Command::new("sh")
                        .args(["-c", &format!("sleep 1; {INSTALL_REVERT} 'Go back to stock was chosen in the app' >> /tmp/box.log 2>&1")])
                        .spawn();
                }
            }
            p::MGMT_UPDATE => {
                let started = match update_hash(&pl[1..]) {
                    Some(want) => start_update(&want),
                    None => {
                        eprintln!("[ocbmd] update: refused a MGMT_UPDATE of {} B (want 64 hex digits)", pl.len() - 1);
                        false
                    }
                };
                self.mgmt_ack(verb, u8::from(!started));
            }
            // The Wi-Fi link's set-up (wifi.rs), over whatever session the host has (a set-up link's comes through
            // Daemon::setup_frame instead). With no Wi-Fi mode only USB's host gets here.
            p::MGMT_WIFI_LINK => {
                let came = if self.wifi.on { self.wifi.via } else { Some(Via::Usb) };
                let ack = self.store_wifi_link(&pl[1..], came);
                self.send(p::CH_MGMT, p::F_SOM | p::F_EOM, &ack);
            }
            // The networks the station hears (scan.rs): answered at once, or a LAST that reads the station by scan.tick.
            // A FORCE is told whether the mic stream to the phone is open (a call, or Siri): CarPlay is not restarted then.
            p::MGMT_WIFI_SCAN => {
                if let Some(r) = self.scan.request(&pl[1..], Instant::now(), self.mic_uplink_on) {
                    self.send(p::CH_MGMT, p::F_SOM | p::F_EOM, &r);
                }
            }
            _ => {}
        }
    }

    /// MGMT_WIFI_LINK's body stored, its apply pending for after the ACK (wifi_tick); the ACK to send, status 0 when
    /// stored. A v1 is the hotspot mode (or the key alone): its ACK is `[82][0E][00]`. A v2's (mode `ap`) carries the AP
    /// the head unit joins, its name and passphrase, and is refused when the box cannot say them yet
    /// (wifi::ap_network); a v2 that changes a mode-ap link's band goes on trial (wifi::next_conf). Anything malformed:
    /// status 1, nothing stored, nothing changed. The log names what changed, never a key, a name, a hash or a password.
    fn store_wifi_link(&mut self, body: &[u8], came: Option<Via>) -> Vec<u8> {
        let mut ack = vec![p::MGMT_ACK, p::MGMT_WIFI_LINK, 1];
        let net = wifi::parse_provision(body).and_then(|prov| match &prov {
            wifi::Provision::Set(c) if c.ap.is_some() => wifi::ap_network(wifi::AP_ROOT).map(|n| (prov, Some(n))),
            _ => Ok((prov, None)),
        });
        let stored = net.and_then(|(prov, n)| {
            // A v2 over the link stored: a band changed while a mode-ap link exists goes on trial (wifi::next_conf).
            let c = match &prov {
                wifi::Provision::Set(c) => Some(match c.ap {
                    Some(band) => wifi::next_conf(wifi::read_link_conf(wifi::LINK_FILE).as_ref(), c.key.clone(), band),
                    None => c.clone(),
                }),
                wifi::Provision::Clear => None,
            };
            wifi::store(c.as_ref(), wifi::LINK_FILE).map(|()| (prov, n)).map_err(|e| {
                eprintln!("[ocbmd] wifi: MGMT_WIFI_LINK could not be stored ({e})");
                "not stored"
            })
        });
        let (what, net) = match stored {
            Err(why) => {
                eprintln!("[ocbmd] wifi: refused a MGMT_WIFI_LINK ({why}); nothing changed");
                return ack;
            }
            Ok((wifi::Provision::Clear, _)) => ("the link removed", None),
            Ok((wifi::Provision::Set(c), n)) if c.ap.is_some() => ("a link key, mode ap", n),
            Ok((wifi::Provision::Set(c), _)) if c.ssid.is_empty() => ("a link key, no hotspot", None),
            Ok((wifi::Provision::Set(_), _)) => ("a link key and a hotspot", None),
        };
        eprintln!("[ocbmd] wifi: MGMT_WIFI_LINK stored ({what}, over {}); applied after the ACK", via_name(came));
        self.wifi.pending = Some((Instant::now() + WIFI_APPLY_AFTER, came, self.wifi.conf.clone()));
        ack[2] = 0;
        for s in net.iter().flat_map(|(name, pass)| [name, pass]) {
            ack.push(s.len() as u8);
            ack.extend_from_slice(s.as_bytes());
        }
        ack
    }

    fn mgmt_ack(&mut self, verb: u8, status: u8) {
        self.send(
            p::CH_MGMT,
            p::F_SOM | p::F_EOM,
            &[p::MGMT_ACK, verb, status],
        );
    }

    /// Build the CCPA-tab info snapshot as compact JSON. Values here are all controlled (MACs, hex,
    /// numbers, fixed daemon names) so hand-rolled JSON needs no escaping. Cheap AND non-blocking: a
    /// few file reads, one /proc scan, one statvfs, and two atomic loads for the Bluetooth state.
    fn box_info_json(&self) -> String {
        let procs = running_procs(&["ocbmd", "iap2d", "carplayd", "btd", "hostapd"]);
        let (rt_total, rt_free) = rootfs_stats_kb();
        // % used = 100 - free%. checked_div guards a zero total (statvfs failure) without a manual `if`.
        let rt_pct = (rt_free * 100)
            .checked_div(rt_total)
            .map_or(0, |free_pct| 100u64.saturating_sub(free_pct));
        let uptime_s: u64 = read_trim("/proc/uptime")
            .split('.')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let wifi_mac = read_trim("/sys/class/net/wlan0/address");
        // Safe on this thread, unlike the ioctl: `show_address` is a sprintf of `hdev->bdaddr` under
        // no HCI lock, and kernfs makes an unregistering attribute fail the open rather than block
        // the reader. Worst case it returns "" mid-teardown.
        let bt_mac = read_trim("/sys/class/bluetooth/hci0/address");
        let serial = read_trim("/etc/serial_number");
        // The name `btd` advertises, from the first request on: `wifi_mac` above stays the live address.
        let name_mac = name_wifi_mac(&wifi_mac, &read_trim(INSTALL_ADDRESSES));
        let name = bt_name_from(&name_mac, &serial); // hex-filtered, so a raw serial is fine here
        let transport = json_escape(&read_trim("/tmp/carplay_transport"));
        let phone = read_trim("/tmp/phone_present") == "1";
        // The `bt_probe` thread's atomics, exactly what box_health_tick reads — the two must not be
        // able to disagree, and NEITHER may probe the controller from this thread (see [`BtProbe`]:
        // an inline `hci0_up()` here wedged the daemon while the radio seam was recovering hci0).
        // Stale => both false, i.e. UNKNOWN reported as not-up.
        let (hci_up, ssp, _fresh) = self.bt.snapshot();
        // MGMT_GET_INFO can arrive with no SUBSCRIBE behind it (the app's CCPA tab polls it), so ask
        // for the SSP sample here too; the answer lands on the probe thread's next pass.
        self.bt.request_ssp();
        let devs = bonded_macs()
            .iter()
            .map(|m| format!("\"{m}\""))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"bt_mac\":\"{bt_mac}\",\"wifi_mac\":\"{wifi_mac}\",\"serial\":\"{ser}\",\
             \"name\":\"{name}\",\"uptime_s\":{uptime_s},\"rootfs_pct\":{rt_pct},\
             \"rootfs_free_kb\":{rt_free},\"ssp\":{ssp},\"hci_up\":{hci_up},\"wlan_ap\":{ap},\
             \"transport\":\"{transport}\",\"host_present\":{host},\"phone_present\":{phone},\
             \"daemons\":{{\"ocbmd\":{d0},\"iap2d\":{d1},\"airplayd\":{d2},\"carplay_wireless\":{d3}}},\
             \"preload\":\"{preload}\",\"install\":\"{install}\",\"update\":\"{update}\",\"update_result\":\"{update_result}\",\
             \"host_name\":\"{host_name}\",\"devices\":[{devs}],\"wifi_link\":{wifi_link}}}",
            wifi_link = self.wifi.info(),
            install = install_mode(INSTALL_MODE_FILE),
            preload = preload_state(PRELOAD_OFF_FILE),
            update = update_state(UPDATE_PENDING, UPDATE_RESULT),
            update_result = json_escape(read_trim(UPDATE_RESULT).lines().next().unwrap_or("")),
            ser = json_escape(&serial),
            host_name = json_escape(self.host_name.as_deref().unwrap_or("")),
            ap = procs[4],
            host = self.present,
            d0 = procs[0],
            d1 = procs[1],
            d2 = procs[2],
            d3 = procs[3],
        )
    }

    /// Note a host's first HELLO ([`HEARD_FILE`]) and the first frame of any other kind after it
    /// ([`ANSWERED_FILE`]): a host sends nothing but HELLO until it has our HELLO_ACK, so that frame is
    /// the proof this side was heard. Once each per boot: a restart starts from the files
    /// ([`host_frames_on_record`]), so the answer may come to another ocbmd than the HELLO did, and the
    /// first HELLO's time stands (the dispatcher's two minutes run from it).
    fn note_host_frame(&mut self, hello: bool) {
        if hello && !self.heard {
            self.heard = true;
            write_uptime_file(HEARD_FILE);
        } else if !hello && self.heard && !self.answered {
            self.answered = true;
            write_uptime_file(ANSWERED_FILE);
        }
    }

    fn handle(&mut self, ch: u16, _flags: u8, pl: &[u8]) {
        // A host's frames after a silence: the moment a Carlink opened the adapter and spoke, placed on the box's clock
        // (the Mac, 13 Nov: one wake got no HELLO_ACK for 21 s and nothing showed which side stalled).
        let now = Instant::now();
        if self.last_frame.map_or(true, |t| now.duration_since(t) >= HOST_SILENCE) {
            eprintln!(
                "[ocbmd] host frames at uptime {} s ({})",
                uptime_text(),
                self.last_frame.map_or_else(|| "the first since ocbmd started".to_string(), |t| format!("after {} s of silence", now.duration_since(t).as_secs()))
            );
        }
        self.last_frame = Some(now);
        self.note_host_frame(ch == p::CH_CTRL && pl.first() == Some(&p::CT_HELLO));
        match ch {
            p::CH_CTRL => {
                if pl.first() == Some(&p::CT_HELLO) {
                    // Host instance nonce (trailing u32 LE, 0 = not supplied). A DIFFERENT nonce while
                    // we still think a host is present means the previous one died without CT_STOP:
                    // its carplayd went with it, but presence never dropped, so nothing would re-ARM.
                    // Flag it for the SUBSCRIBE that follows. Same nonce = the same host reattaching
                    // (USB blip, client rebuilt) over a session that never ended — nothing to re-arm.
                    // Carried out of the two parse blocks below only so the unconditional HELLO line
                    // (see below) can report what this HELLO actually said, including when nothing
                    // changed. 0 / "" read as "the host did not supply one".
                    let mut inst = 0u32;
                    let mut label = String::new();
                    if pl.len() >= 6 {
                        inst = u32::from_le_bytes([pl[2], pl[3], pl[4], pl[5]]);
                        if inst != 0 {
                            // `subscribed` as well as `present`, deliberately: this flag means "the
                            // previous host died mid-session without CT_STOP", and only a SUBSCRIBEd
                            // host has a session to die in. A predecessor that sent CT_STOP already
                            // went fully idle (both flags false), so its successor's HELLO reads as
                            // what it is — a fresh attach, not a replacement.
                            if self.present
                                && self.subscribed
                                && self.host_instance.is_some_and(|prev| prev != inst)
                            {
                                eprintln!(
                                    "[ocbmd] session: host instance changed while present ({:?} -> {inst:#010x}) — previous host died without CT_STOP; will re-arm",
                                    self.host_instance
                                );
                                self.host_replaced = true;
                            }
                            self.host_instance = Some(inst);
                        }
                    }
                    // Not a replacement, but a HELLO all the same while a session is live: the same host
                    // rebuilt its link and lost its A/V keys with it. The SUBSCRIBE that follows re-keys.
                    self.host_reattached = self.present && self.subscribed && !self.host_replaced;
                    // A USB-only start stays one while this host is there, silent or not, until its CT_STOP.
                    self.wifi.back = None;
                    // Optional host label after the nonce. Additive and length-tolerant in both
                    // directions: an older host sends nothing and is unchanged, and an older box
                    // ignores the extra bytes exactly as this one used to.
                    if pl.len() > 6 {
                        let raw: String = String::from_utf8_lossy(&pl[6..])
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(64)
                            .collect();
                        label = raw.trim().to_string();
                        if !label.is_empty() && self.host_name.as_deref() != Some(label.as_str()) {
                            eprintln!("[ocbmd] session: host identifies as {label:?}");
                            self.host_name = Some(label.clone());
                        }
                    }
                    // REATTACH RESYNC: a HELLO means a fresh host session. Discard any stale outbound
                    // bytes left from a prior session so the new host sees HELLO_ACK first, not a
                    // leftover A/V/bulk frame (the "no HELLO_ACK" desync). The host also drains stale
                    // frames until the ACK; together they make host reconnects clean without an
                    // ocbmd restart. (host->box self-resyncs on magic in the reassembler.)
                    self.out_hi.clear();
                    self.out_video.clear();
                    self.out_alt_video.clear();
                    self.out_tunnel.clear();
                    self.out_audio.clear();
                    self.out_lo.clear();
                    // out_console too: it is the one queue that can be resting MID-FRAME under a
                    // console flood, and clearing `wire_owner` below without emptying it would splice
                    // HELLO_ACK into the middle of that half-written frame — the very desync this
                    // block exists to prevent.
                    self.out_console.clear();
                    // out_log for the same reason: it can rest mid-frame, and `wire_owner` is
                    // cleared below.
                    self.out_log.clear();
                    // Every queue was just emptied, so no queue is still mid-frame. Leaving a stale
                    // owner here would make the next drain() try to "finish" a queue that no longer
                    // has the frame it was writing. A frame the relay pipe already holds part of goes
                    // out cut short (`start_acc_relay`): the host drops everything before HELLO_ACK,
                    // its reassembler resyncs on the next header, and it re-sends HELLO every 500 ms.
                    self.wire_owner = None;
                    // Fresh session, fresh flow-control state: a stale `lo_resync` would silently
                    // drop the new session's bulk frames until the next F_SOM, and stale
                    // capped/backpressured flags would mis-gate the transition-only logging.
                    self.lo_resync = false;
                    self.lo_capped = false;
                    self.av_backpressured = false;
                    self.seq = 0;
                    // A metadata replay still waiting was the last host's: this host's SUBSCRIBE asks for its own.
                    self.meta_keep.cancel();
                    let mut caps =
                        p::CAP_CONSOLE | p::CAP_FILE | p::CAP_PHONE_POLICY | p::CAP_PAIR_WINDOW
                        | p::CAP_INSTALL | p::CAP_PHONE_SWITCH | p::CAP_WIFI_LINK | p::CAP_WIFI_SCAN;
                    if std::path::Path::new(UPDATE_SCRIPT).exists() {
                        caps |= p::CAP_UPDATE;
                    }
                    // Unconditional: everything above logs only CHANGES, so a host reattaching with
                    // the same nonce and label — the ordinary case, and the one a "why is there no
                    // HELLO in the log" investigation starts from — left no trace at all.
                    eprintln!(
                        "[ocbmd] HELLO nonce={inst:#010x} caps={caps:#x} label={label:?} replaced={} reattached={} uptime={} s",
                        self.host_replaced,
                        self.host_reattached,
                        uptime_text()
                    );
                    let mut a = [0u8; 7];
                    a[0] = p::CT_HELLO_ACK;
                    a[1] = p::VERSION;
                    a[2..6].copy_from_slice(&caps.to_le_bytes());
                    a[6] = if self.ptm.is_some() {
                        p::MODE_CONSOLE
                    } else {
                        p::MODE_PROJECTION
                    };
                    self.send(p::CH_CTRL, p::F_SOM | p::F_EOM, &a);
                    // A host has used this adapter: no set-up network on it from now on (setup.rs).
                    setup::host_seen();
                } else if pl.len() >= 2 && pl[0] == p::CT_MODE_SELECT && pl[1] == p::MODE_CONSOLE {
                    self.start_console();
                } else if pl.len() >= 9 && pl[0] == p::CT_SETTIME {
                    // host->box clock sync (no RTC battery): apply the wall clock, then ack
                    // back the seconds actually set so the host can confirm.
                    let secs = u64::from_le_bytes(pl[1..9].try_into().unwrap());
                    // `time_t` is 32-bit on the shipped armv7 musl build (libc applies its time64
                    // cfg to riscv32 only), so `secs as _` would WRAP past 2038-01-19 and set an
                    // arbitrary past date while acking success. Refuse instead — a box with an
                    // obviously wrong clock fails pairing loudly; one silently set to 1902 does not.
                    // `try_into`, not `as`: the target type is inferred from `tv_sec`, so this
                    // rejects what would not fit instead of naming the deprecated `libc::time_t`.
                    let secs_t = secs.try_into();
                    let mut ok = false;
                    if let Ok(sec) = secs_t {
                        // Built field-by-field from `zeroed()`, NOT with a struct literal. Under
                        // `musl32_time64` (required on riscv32 — see c2air/README.md) these types carry
                        // private padding fields and a literal will not compile. This form builds on
                        // every target.
                        let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
                        tv.tv_sec = sec;
                        ok = unsafe { libc::settimeofday(&tv, std::ptr::null()) } == 0;
                    } else {
                        eprintln!("[ocbmd] settime: REJECTED secs={secs} — out of range for this target's time_t");
                    }
                    if let (false, Ok(sec)) = (ok, secs_t) {
                        // Defensive second attempt. NOTE: the original riscv32 failure here was NOT a
                        // missing `SYS_settimeofday` — that first diagnosis was wrong. The real cause
                        // was the `libc` crate defaulting 32-bit musl to a 32-bit `time_t`, so this
                        // struct was 8 bytes where the time64 kernel wanted 16 and the call returned
                        // EINVAL. With the cfg set, plain `settimeofday` works on riscv32 and this
                        // branch is not taken. It is kept only because it is nearly free.
                        //
                        // A FALLBACK rather than an arch cfg on purpose: armv7 keeps its exact
                        // existing behaviour, since this only runs after a failure.
                        let first = std::io::Error::last_os_error();
                        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
                        ts.tv_sec = sec;
                        ok = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } == 0;
                        if ok {
                            eprintln!("[ocbmd] settime: settimeofday failed ({first}); clock_settime applied");
                        } else {
                            // Report BOTH errnos. The old code discarded them entirely, which made a
                            // one-line "rejected" the only symptom and cost a session to diagnose.
                            eprintln!(
                                "[ocbmd] settime: FAILED secs={secs} (tv_sec width {}B) — settimeofday: {first}; clock_settime: {}",
                                std::mem::size_of::<libc::time_t>(),
                                std::io::Error::last_os_error()
                            );
                        }
                    }
                    let mut a = [0u8; 10];
                    a[0] = p::CT_SETTIME;
                    a[1..9].copy_from_slice(&secs.to_le_bytes());
                    a[9] = if ok { 0 } else { 1 }; // 0 = applied, 1 = settimeofday failed
                    self.send(p::CH_CTRL, p::F_SOM | p::F_EOM, &a);
                } else if pl.first() == Some(&p::CT_SUBSCRIBE) {
                    // A replaced host — one whose predecessor died WITHOUT CT_STOP — owes a clean
                    // re-arm: its carplayd is gone (or bound to the dead host) and presence never
                    // dropped, so only a forced GONE->PRESENT edge makes the supervisor spawn a new
                    // one. A host that closed cleanly needs nothing here: CT_STOP already went idle,
                    // so `set_present(true)` below IS the edge.
                    let replaced = std::mem::take(&mut self.host_replaced);
                    let reattached = std::mem::take(&mut self.host_reattached);
                    // Diagnostic only (there is no warm-reuse path left to gate on it): says whether
                    // this SUBSCRIBE re-pushed the same YAML the previous one did.
                    let cfg_changed = self.cfg.as_slice() != &pl[1..];
                    // host receiver active: record its ephemeral config, stamp liveness, go present
                    self.subscribed = true;
                    self.last_hb = Some(Instant::now());
                    self.hb_unsub_nudged_at = None; // the unsubscribed-heartbeat nudge is spent
                    self.wifi.back = None; // a host with no HELLO here holds a USB-only start as one with it does
                    // FRESH-SESSION A/V RESYNC (2026-09-03). CT_HELLO clears these already; a SUBSCRIBE
                    // that did NOT follow a HELLO (a host re-arming over an attach that is still up)
                    // would otherwise hand the receiver the PREVIOUS session's queued tail — a partial
                    // seam message that its byte-stream reassembly splices onto the next producer's
                    // first bytes. Normally a no-op: each A/V stream is gated to one in-flight frame.
                    self.out_video.clear();
                    self.out_alt_video.clear();
                    self.out_tunnel.clear();
                    self.out_audio.clear();
                    // If one of those was resting MID-FRAME it owns the wire, and leaving the owner set
                    // would make the next drain() try to finish a frame its queue no longer holds (the
                    // same hazard the CT_HELLO block documents). The receiver resyncs on the OCBM magic,
                    // so the cost is the single truncated frame we just chose to abandon.
                    if matches!(
                        self.wire_owner,
                        Some(Wire::Video) | Some(Wire::AltVideo) | Some(Wire::Tunnel) | Some(Wire::Audio)
                    ) {
                        self.wire_owner = None;
                    }
                    self.phone_state = None; // re-emit current phone state to this (fresh) host
                    self.last_phone_check = None; // ...and read the flag on the very next tick
                    self.pairing_code = None; // re-emit any live pairing code to this (fresh) host
                    self.phone_ident = None; // re-emit who the phone is to this (fresh) host
                    self.bt_phase = None; // and re-emit the current BT phase, so a host attaching
                                          // mid-handshake is not blind until the next transition
                                          // (which may never come).
                    self.last_box_health_check = None; // ...and let it re-emit immediately, not up to
                                                       // 2 s later on the next throttle window

                    // Re-sample SSP: a new session may have re-run bring-up. A REQUEST, not a probe —
                    // the `hciconfig` fork happens on the bt_probe thread and lands within one 2 s
                    // pass. So this session's FIRST CT_BOX_HEALTH can be one BH_SSP bit short, and
                    // the mirror sends a second frame when it arrives. That is the trade for never
                    // forking on this thread; the host already handles BOX_HEALTH as a change stream.
                    self.bt.request_ssp();
                    self.box_health = None; // re-emit the box's readiness to this (fresh) host, so it
                                            // can evaluate "am I green AND is the box green" without
                                            // having to poll MGMT_GET_INFO first
                    self.proj_mode = None; // likewise the projection mode: a host that re-attaches
                                           // to a box already owned by AA (or CarPlay) must learn
                                           // which engine to run without waiting for a re-arm.
                    self.cfg = pl[1..].to_vec();
                    // Land the ephemeral YAML for carplayd to read per connection (task #5 / docs/carplay/04_CAPABILITIES_AND_CONFIG.md).
                    write_cfg_file(&self.cfg);
                    // A fresh SUBSCRIBE's YAML is authoritative over any prior CT_RADIO inhibit.
                    //
                    // This clear is UNCONDITIONAL on purpose, and an attempt to make it conditional
                    // (hold the inhibit across a same-host/same-cfg reattach, so a host could return
                    // to the box without waking its radios under a live session) was reverted. It did
                    // not work and it was not safe:
                    //
                    //   - Inert where it was wanted. Losing the box stops heartbeats, and after
                    //     HEARTBEAT_GRACE (10 s) `go_idle` clears both `self.cfg` and the inhibit. A
                    //     real USB re-enumeration round trip on the host — detach, attach intent,
                    //     permission, claim, HELLO retries, MFi — takes far longer than that, so the
                    //     SUBSCRIBE that eventually arrives always sees an empty cfg, reads as
                    //     changed, and clears anyway.
                    //   - Unsafe where it did fire. The only window it covered was a quick Stop/Start
                    //     by the same process with unchanged settings, which is exactly where holding
                    //     the inhibit strands the box: `wireless_up()` returns early on the flag, no
                    //     BT phase is ever emitted, so the host arms no watchdog and never learns.
                    //
                    // The host keeps this lever by RE-ASSERTING CT_RADIO off after it reattaches,
                    // which does not depend on the box remembering anything across a session boundary.
                    let _ = std::fs::remove_file(RADIO_OFF_FLAG);
                    eprintln!(
                        "[ocbmd] session: SUBSCRIBE ({} B config, cfg_changed={cfg_changed} replaced={replaced} reattached={reattached})",
                        self.cfg.len()
                    );
                    // The hotspot mode's fallback (btd's link_fallback.rs): a host attaching while its flag stands,
                    // over any transport, holds it: it does not lapse (Daemon::keeper_tick). A link stored: one stat.
                    if self.wifi.conf.is_some() {
                        if let Some(flag) = wifi::fallback_since(&self.wifi.keeper) {
                            let now = Instant::now();
                            let up = now.saturating_duration_since(self.wifi.started);
                            if self.wifi.kw.hold(now, std::time::SystemTime::now(), up, flag) {
                                eprintln!("[ocbmd] wifi: a host attached while btd's fallback stands: it stays");
                            }
                        }
                    }
                    // M2: a host attaching to the session this adapter started (or kept after its last host left), or
                    // replacing the one attached. Its config is kept for the next power-up's session.
                    let m2 = self.selfs.as_ref().map(|ss| (!ss.attached || replaced, ss.cfg.as_slice() != &pl[1..]));
                    if self.wifi.conf.is_some() {
                        keep_session_cfg(&pl[1..]);
                    }
                    if let Some((true, differs)) = m2 {
                        if let Some(ss) = self.selfs.as_mut() {
                            ss.attached = true;
                            ss.left = None;
                            wifi::set_parked(false);
                            if differs {
                                ss.cfg = pl[1..].to_vec();
                            }
                        }
                        if differs {
                            // Another config than the session runs with: the session starts again with the host's.
                            eprintln!("[ocbmd] wifi: a host attaches with another config than the running session's: the session restarts with it");
                            self.rearm_presence_silently();
                        } else {
                            // The session goes on: fresh A/V keys and a keyframe (the reattach path's re-key), and the
                            // live CT_PROJ_MODE after the replay says it runs.
                            eprintln!("[ocbmd] wifi: a host attaches to the running session (re-keying its A/V seams)");
                            self.rekey_av = true;
                            self.attach_live = true;
                            self.meta_attach("a host attached to the running session");
                        }
                        self.send(
                            p::CH_CTRL,
                            p::F_SOM | p::F_EOM,
                            &[p::CT_SESSION_EVENT, p::SEV_HOST_PRESENT],
                        );
                    } else if replaced {
                        // A REPLACEMENT host whose predecessor died without CT_STOP: presence never
                        // dropped, so it owes the teardown+re-arm CT_STOP would have done. carplayd
                        // re-establishes on the GONE->PRESENT edge. Silently, though — see
                        // rearm_presence_silently.
                        self.rearm_presence_silently();
                        self.send(
                            p::CH_CTRL,
                            p::F_SOM | p::F_EOM,
                            &[p::CT_SESSION_EVENT, p::SEV_HOST_PRESENT],
                        );
                    } else if self.present {
                        // Presence never dropped — a re-SUBSCRIBE by the SAME host (config re-push, or a
                        // reconnect inside the heartbeat grace). Confirm presence explicitly: set_present's
                        // edge guard would otherwise swallow the event.
                        //
                        // After a HELLO it is the reconnect, and the session goes on under a host whose
                        // keys are gone: hand them again (`rekey_av`). A config re-push has no HELLO and
                        // keeps its keys, so it is left alone.
                        self.rekey_av |= reattached;
                        // Wi-Fi mode: the same host back over the running session (its link lost within the
                        // heartbeat grace) is told at once that the session runs, by the live CT_PROJ_MODE after the
                        // replay, as at an attach (notes/carlink.md 9): without it the 24 Nov bench's reconnect waited
                        // out Carlink's 3 s hold, since ss.attached stays true across a lost link and so this is not
                        // the attach branch above. A session the host started is the same to Carlink (its hold ends
                        // the same way). And it is handed what the phone said meanwhile, which went to the sink.
                        if reattached && self.wifi.on {
                            self.attach_live = true;
                            self.meta_attach("the same host re-attached");
                        }
                        self.send(
                            p::CH_CTRL,
                            p::F_SOM | p::F_EOM,
                            &[p::CT_SESSION_EVENT, p::SEV_HOST_PRESENT],
                        );
                    } else {
                        // The GONE->PRESENT edge the supervisor arms on — deferred if the preceding
                        // GONE cannot have been sampled yet. See `raise_presence`.
                        self.raise_presence(Instant::now());
                    }
                } else if pl.first() == Some(&p::CT_HEARTBEAT) {
                    let now = Instant::now();
                    self.last_hb = Some(now);
                    if self.subscribed {
                        self.set_present(true); // recover if a prior beat had lapsed
                    } else {
                        // A heartbeat from a host this daemon has NEVER seen SUBSCRIBE (2026-09-05).
                        // The host only beats while IT believes it is subscribed, so this is exactly
                        // "a host that believes a config is in force when it is not" — the box-side
                        // signal that existed all along and was discarded here. It fired for real:
                        // the supervisor's L2 watchdog restarted ocbmd (`ocbmd wedged (alive mtime
                        // stale >=1min, gadget CONFIGURED, pid=71)`), the fresh daemon unlinked
                        // /tmp/carplay_cfg.yaml at startup, the app kept heartbeating into it with
                        // `subscribed=true` on its side, and the still-running carplayd_wl served the
                        // reconnecting phone compiled defaults (1920×720/H.264 against a pushed
                        // 2400×960/HEVC) for hours.
                        //
                        // Answer with `SEV_HOST_GONE`: the app decodes it as "the box dropped my
                        // subscription", sets its `subscribed=false` and re-SUBSCRIBEs immediately
                        // (OCBMClient.swift, `ctSessionEvent` arm), which re-lands the config and
                        // re-arms the supervisor. Once per nudge window, not per beat — the host
                        // beats at 1 Hz and its 1 Hz tick also re-sends SUBSCRIBE while unsubscribed,
                        // so one nudge is normally enough; the window is for a host whose first
                        // re-SUBSCRIBE write failed. Not `set_present(false)`: presence never rose,
                        // so there is no edge to drop and `/tmp/host_present` is already 0.
                        let due = match self.hb_unsub_nudged_at {
                            None => true,
                            Some(t) => now.duration_since(t) >= HB_UNSUBSCRIBED_NUDGE,
                        };
                        if due {
                            self.hb_unsub_nudged_at = Some(now);
                            eprintln!(
                                "[ocbmd] HEARTBEAT from an unsubscribed host — it believes it is \
                                 subscribed (config NOT in force on this daemon); re-SUBSCRIBE \
                                 required, sending SEV_HOST_GONE"
                            );
                            self.send(
                                p::CH_CTRL,
                                p::F_SOM | p::F_EOM,
                                &[p::CT_SESSION_EVENT, p::SEV_HOST_GONE],
                            );
                        }
                    }
                } else if pl.first() == Some(&p::CT_STOP) {
                    // A clean host close IS the end of the session. Take the identical path heartbeat
                    // loss takes — `go_idle`, the one host-gone routine — so the `/tmp/host_present`
                    // 1->0 edge lands NOW and the supervisor runs its complete wireless teardown back
                    // to IDLE (the phone disconnects with it). No grace: the box previously held the
                    // session warm for 5 s hoping for a relaunch, which left a host-less projection
                    // running and the phone attached to nobody.
                    //
                    // SILENT (`notify_host = false`): the host has already detached, so a SEV_HOST_GONE
                    // would sit unread in the gadget FIFO and be the FIRST frame the NEXT host reads —
                    // see `go_idle`'s contract. The supervisor's teardown rides the flag file, not the
                    // event, so it is unaffected.
                    if self.selfs.is_some() {
                        // M2: the session is the adapter's: it goes on parked for SELF_HOLD for a host to attach.
                        self.self_session_host_left("it sent CT_STOP", false);
                    } else {
                        eprintln!("[ocbmd] session: STOP — host closed, ending the projection session");
                        self.go_idle(false);
                    }
                    // Wi-Fi mode: the host has left, so another may take the box at once (wifi.rs, one host at a time).
                    if self.wifi.on {
                        self.release_box("it sent CT_STOP");
                    } else if self.wifi.conf.is_some() {
                        // A USB-only start: back to Wi-Fi hosts once USB is quiet (Daemon::back_at), and with no
                        // session without a host at that start: this host ended its own (Daemon::mark_back_after_stop).
                        self.wifi.back = Some(Instant::now());
                        self.wifi.back_stopped = true;
                    }
                    // The hotspot mode's fallback (btd's link_fallback.rs): a host that ends its session (Reset
                    // connection, Close app, the display off) asks for the hotspot link again. Its flag goes and a
                    // keeper starts; the AP follows the station from its next start, never in the middle of a session.
                    // A lapse marker stays (wifi::lapsed_clear only at a new set-up): a Reset connection over the
                    // hotspot link must not let btd give the link up again and strand that host once more.
                    if wifi::fallback_clear(&self.wifi.keeper, "a host's CT_STOP") {
                        wifi::keeper_ensure(self.wifi.keeper.clone());
                    }
                } else if pl.first() == Some(&p::CT_RADIO) {
                    // App-commanded mid-session radio kill switch (docs/carplay/04_CAPABILITIES_AND_CONFIG.md radio gating). Actuation
                    // rides the proven flag-file→supervisor pattern (see /tmp/wireless_restart): the
                    // supervisor's 1 Hz loop observes the flag edge and runs wireless_down/up. This
                    // deliberately does NOT ride a config re-push — a mid-session CT_SUBSCRIBE with a
                    // changed cfg forces the R3 present-cycle session rebuild, which a radio toggle
                    // must not cause.
                    match pl.get(1) {
                        Some(0) => {
                            let _ = std::fs::write(RADIO_OFF_FLAG, "1");
                            eprintln!("[ocbmd] session: CT_RADIO off (radios inhibited)");
                        }
                        Some(1) => {
                            let _ = std::fs::remove_file(RADIO_OFF_FLAG);
                            eprintln!("[ocbmd] session: CT_RADIO on (inhibit cleared; cfg governs)");
                        }
                        other => eprintln!("[ocbmd] session: CT_RADIO bad arg {other:?} (ignored)"),
                    }
                } else if pl.first() == Some(&p::CT_PAIR_CONFIRM) {
                    // [CT_PAIR_CONFIRM][accept u8] — the user's answer to the CT_PAIRING_CODE prompt,
                    // forwarded to btd's control port. That daemon owns the radio and the
                    // SSP agent; ocbmd only mirrors `/tmp/pairing_code` outward, so the answer has to
                    // cross back over a seam rather than a flag file: a flag would have to be RACE-free
                    // against the agent's own clear, and this direction is a single bounded request.
                    //
                    // A short frame is a CANCEL, not a pair: the safe direction for an unparseable
                    // request is to refuse a bond nobody confirmed, never to complete one.
                    let accept = pl.get(1).is_some_and(|&b| b != 0);
                    self.send_pair_answer(accept);
                } else if pl.first() == Some(&p::CT_LOG_CTL) {
                    // [CT_LOG_CTL][enabled u8][cap_kb u16 LE]. A short frame reads as "disable with
                    // the default cap", which is the safe direction: an unparseable request must
                    // never leave a stream running that the host does not know about.
                    let enable = pl.get(1).is_some_and(|&b| b != 0);
                    let cap_kb = if pl.len() >= 4 {
                        u16::from_le_bytes([pl[2], pl[3]])
                    } else {
                        0
                    };
                    let was = self.log.enabled;
                    self.log_reset(); // both directions start from the off state
                    self.log.cap = cap_kb as u64 * 1024; // 0 => LogTail::cap_bytes' default
                    self.log.enabled = enable;
                    // Fire on the very next tick rather than up to LOG_TICK later, the same
                    // `last_*_check = None` trick the phone/box-health mirrors use on SUBSCRIBE.
                    self.log.last_check = None;
                    eprintln!(
                        "[ocbmd] log stream {} (cap {} KiB{})",
                        if enable { "ENABLED — from offset 0" } else { "disabled" },
                        self.log.cap_bytes() / 1024,
                        if was == enable { ", unchanged" } else { "" }
                    );
                }
            }
            p::CH_CONSOLE => {
                if let Some(ptm) = self.ptm.as_mut() {
                    let _ = ptm.write_all(pl);
                }
            }
            p::CH_FILE => self.handle_file(pl),
            p::CH_INPUT => self.forward_input(pl), // HID input host -> carplayd -> iPhone (task #20)
            p::CH_MIC => self.forward_mic(pl), // mic PCM host -> carplayd -> iPhone (type-100 uplink)
            p::CH_MGMT => self.handle_mgmt(pl), // box management (the app's "CCPA" tab)
            _ => {}
        }
    }
}

/// A stored MGMT_WIFI_LINK is applied this long after its ACK was queued, so the ACK reaches the host over the session
/// that asked before that session's link may close.
const WIFI_APPLY_AFTER: Duration = Duration::from_millis(500);

/// "USB", "Wi-Fi link 3", or "no transport", for the log.
fn via_name(v: Option<Via>) -> String {
    match v {
        Some(Via::Usb) => "USB".to_string(),
        Some(Via::Wifi(id)) => format!("Wi-Fi link {id}"),
        None => "no transport".to_string(),
    }
}

/// The Wi-Fi link's side of the daemon: who holds the box, and the set-up applied (wifi.rs). Reached only in Wi-Fi
/// mode (`wifi.on`), save [`Daemon::wifi_tick`]'s apply of a link set up over USB.
impl Daemon {
    /// May a frame from `via` be handled? Its transport's host holds the box, or takes it now. USB ALWAYS: a host on
    /// the cable takes the box with any frame, from a Wi-Fi holder too (physical presence beats radio; 2.7.1 took any
    /// host on the cable; on a reader-only start only a frame [`Daemon::usb_frame`] found a host's comes here). Over
    /// Wi-Fi only the HELLO, which is all a host sends until its HELLO_ACK, and only from a holder that has not spoken
    /// within [`wifi::HOLD_SILENCE`] (whoever it is: the listener closes a new connection before its hello while the
    /// holder is fresh, so no nonce of the holder's could move the box sooner).
    fn admit(&mut self, via: Via, ch: u16, pl: &[u8], now: Instant) -> Admit {
        if self.wifi.via == Some(via) {
            // The listener's view of "busy" follows, at most once a second (a frame can come thousands of times a second).
            if self.wifi.busy_published.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1)) {
                self.wifi.publish_busy(Some(now));
            }
            self.wifi.last_host_frame = Some(now);
            return Admit::Take;
        }
        if via != Via::Usb {
            if wifi::hello_nonce(ch, pl).is_none() {
                return Admit::Refuse("its first frame was no HELLO");
            }
            if self.wifi.holder_fresh(now) {
                return Admit::Refuse("another host holds the box");
            }
        }
        self.take_box(via, now);
        Admit::Take
    }

    /// A frame from USB (the loop's): the set-up window and every set-up link end at once, in Wi-Fi mode USB takes the
    /// box ([`Daemon::admit`]), and the frame is handled, as every USB frame was in 2.7.1. On a reader-only start
    /// (usb_direct) only a USB host's frame does that ([`Daemon::usb_host_on_reader_only`]), and ocbmd restarts for
    /// it; any other is set aside.
    fn usb_frame(&mut self, ch: u16, flags: u8, pl: &[u8], now: Instant) {
        if self.wifi.usb_direct && !self.usb_host_on_reader_only(ch, pl, now) {
            return;
        }
        if self.setup.phase != setup::Phase::Over || self.wifi.links.iter().any(|l| l.setup) {
            self.setup_end("a USB host spoke");
        }
        if self.wifi.on || self.wifi.usb_direct {
            self.admit(Via::Usb, ch, pl, now); // on a reader-only start (usb_direct): ocbmd restarts for this host
        }
        self.handle(ch, flags, pl);
    }

    /// A reader-only start's USB frame (1 Dec 2026): is it a host's? Its HELLO is (a host sends it first and repeats
    /// it until its HELLO_ACK), and so are frames with no HELLO that keep coming ([`wifi::usb_run`]): a host whose
    /// session outlived an ocbmd relaunch beats on with no HELLO. Either is said in one line, and ocbmd restarts for
    /// one USB-only start ([`Daemon::take_box`]). Any other frame is set aside, not handled and no host's: one left
    /// over from before this start can come once its read is posted (on the 1 Dec bench a CT_STOP or a heartbeat sent
    /// the adapter straight back to USB only, three times). The first a start sets aside is said, the rest counted.
    fn usb_host_on_reader_only(&mut self, ch: u16, pl: &[u8], now: Instant) -> bool {
        let aside = self.wifi.usb_aside; // set aside before this frame
        let why = match wifi::hello_nonce(ch, pl) {
            Some(nonce) => {
                let into = now.saturating_duration_since(self.wifi.started).as_secs();
                let before = match aside {
                    0 => String::new(),
                    1 => ", after 1 USB frame with no HELLO set aside".to_string(),
                    n => format!(", after {n} USB frames with no HELLO set aside"),
                };
                format!("a USB host's HELLO (nonce={nonce:#010x}) {into} s into this start{before}")
            }
            None => {
                let (run, live) = wifi::usb_run(self.wifi.usb_run, now);
                self.wifi.usb_run = Some(run);
                if !live {
                    self.wifi.usb_aside += 1;
                    if aside == 0 {
                        let first = pl.first().map_or_else(|| "none".to_string(), |b| format!("{b:#04x}"));
                        eprintln!(
                            "[ocbmd] wifi: a USB frame that is no HELLO set aside on a reader-only start (ch {ch:#06x}, \
                             first byte {first}, {} B); more are counted",
                            pl.len()
                        );
                    }
                    return false;
                }
                let (n, span) = (run.frames, run.last.saturating_duration_since(run.first).as_secs());
                format!("USB frames that keep coming with no HELLO ({n} in {span} s, {aside} set aside): a live USB host")
            }
        };
        eprintln!("[ocbmd] wifi: {why}; restarting for one USB-only start");
        true
    }

    /// Give the box to `via`'s host: the loop's output becomes its transport's, the previous holder's Wi-Fi link (if
    /// any) closes, and what was queued for the previous holder goes.
    fn take_box(&mut self, via: Via, now: Instant) {
        let old = self.wifi.via;
        let out = match via {
            Via::Usb if self.wifi.usb_direct => {
                // This unit's driver serializes reads and writes: the Wi-Fi side's USB reader would keep the loop's
                // writes out. One plain USB start serves this host, said by Daemon::usb_host_on_reader_only; the host's
                // own HELLO retry, or its next heartbeat, carries on there.
                wifi::set_usb_once();
                if cfg!(test) {
                    return; // the tests stop at the decision (USB_ONCE_FLAG written): the exit is the process's
                }
                clear_session_state_for_exit(INSTALL_MODE_FILE, start_install_finish);
                std::process::exit(0);
            }
            Via::Usb => match self.wifi.usb_out.take() {
                Some(f) => f,
                None => return,
            },
            Via::Wifi(id) => {
                let Some(i) = self.wifi.link_index(id) else { return };
                self.wifi.links[i].admitted = true;
                match self.wifi.links[i].to_host.take() {
                    Some(f) => f,
                    None => return,
                }
            }
        };
        let prev = std::mem::replace(&mut self.acc, out);
        match old {
            Some(Via::Usb) => self.wifi.usb_out = Some(prev),
            Some(Via::Wifi(oid)) => {
                drop(prev);
                if let Some(i) = self.wifi.link_index(oid) {
                    self.wifi.links[i].close();
                }
            }
            None => {}
        }
        self.clear_output();
        self.wifi.via = Some(via);
        self.wifi.last_host_frame = Some(now);
        self.wifi.publish_busy(Some(now));
        let peer = match via {
            Via::Wifi(id) => self.wifi.link_index(id).map(|i| format!(" from {}", wifi::peer_short(&self.wifi.links[i].peer))).unwrap_or_default(),
            Via::Usb => String::new(),
        };
        eprintln!("[ocbmd] wifi: the host over {}{peer} holds the box (before: {})", via_name(Some(via)), via_name(old));
    }

    /// Nobody holds the box now: the loop's output goes to the sink, so nothing queues for a host that is not there.
    fn release_box(&mut self, why: &str) {
        let Some(old) = self.wifi.via.take() else { return };
        self.wifi.publish_busy(None);
        let prev = std::mem::replace(&mut self.acc, wifi::sink());
        if old == Via::Usb {
            self.wifi.usb_out = Some(prev);
        }
        self.clear_output();
        self.meta_keep.cancel();
        eprintln!("[ocbmd] wifi: the host over {} let the box go ({why})", via_name(Some(old)));
    }

    /// Every output queue emptied and no queue mid-frame: they were the previous holder's.
    fn clear_output(&mut self) {
        for q in [
            &mut self.out_hi,
            &mut self.out_audio,
            &mut self.out_video,
            &mut self.out_alt_video,
            &mut self.out_tunnel,
            &mut self.out_console,
            &mut self.out_log,
            &mut self.out_lo,
        ] {
            q.clear();
        }
        self.wire_owner = None;
        self.lo_resync = false;
    }

    /// A Wi-Fi link's input ended: drop it, and if its host held the box, the box is free. The session itself goes on
    /// as after a USB host stopped reading: the heartbeat grace decides, and the same host's next link re-attaches.
    fn link_lost(&mut self, idx: usize) {
        let l = self.wifi.links.remove(idx);
        if self.wifi.via == Some(Via::Wifi(l.id)) {
            self.release_box("its link ended");
        }
        if l.setup {
            self.setup_session_over(l.id);
        }
    }

    /// Set-up link `id` has ended, for whatever reason: the listener may take the next client, its code comes off the
    /// adapter's Bluetooth, a session that showed one and set nothing up counts toward the abuse limit, and the set-up
    /// network goes with the last session after the 10 minutes.
    fn setup_session_over(&mut self, id: u64) {
        self.setup.link_ended();
        let showed = self.setup.code_for == Some(id);
        self.setup.code_off();
        if showed && !self.setup.linked && self.setup.up() {
            self.setup.failed += 1;
            if self.setup.failed >= setup::FAILED_LIMIT {
                setup::closed_for_boot();
                self.setup_end("the abuse limit; closed until the next power-up");
                return;
            }
        }
        if self.setup.phase == setup::Phase::Finishing {
            self.setup_end("its last session is over");
        }
    }

    /// One frame from Wi-Fi link `idx` (the loop's): a set-up link's to [`Daemon::setup_frame`], a host's through the
    /// one-host gate ([`Daemon::admit`]). False: the link is to close.
    fn link_frame(&mut self, idx: usize, ch: u16, flags: u8, pl: &[u8], now: Instant) -> bool {
        let id = self.wifi.links[idx].id;
        if self.wifi.links[idx].setup {
            return self.setup_frame(idx, ch, pl);
        }
        match self.admit(Via::Wifi(id), ch, pl, now) {
            Admit::Take => {
                self.handle(ch, flags, pl);
                true
            }
            Admit::Refuse(why) => {
                eprintln!("[ocbmd] wifi: link {id} refused: {why}; closed");
                false
            }
        }
    }

    /// A set-up link's frame (M3): CT_HELLO and MGMT_WIFI_LINK with a body, nothing else, each answered on that link
    /// itself. A set-up link never holds the box and is never a host: the session's queues, sequence, host instance
    /// and the install's records (`heard`, `answered`) stay as they were, and USB's frames go on being taken. Anything
    /// else closes it (Carlink sends nothing else). False: the link is to close.
    fn setup_frame(&mut self, idx: usize, ch: u16, pl: &[u8]) -> bool {
        let id = self.wifi.links[idx].id;
        let answer = match (ch, pl.first()) {
            (p::CH_CTRL, Some(&p::CT_HELLO)) => {
                let mut a = vec![p::CT_HELLO_ACK, p::VERSION];
                a.extend_from_slice(&p::CAP_WIFI_LINK.to_le_bytes());
                a.push(p::MODE_PROJECTION);
                a
            }
            (p::CH_MGMT, Some(&p::MGMT_WIFI_LINK)) if pl.len() > 1 => {
                let ack = self.store_wifi_link(&pl[1..], Some(Via::Wifi(id)));
                self.setup.linked |= ack[2] == 0;
                ack
            }
            _ => {
                eprintln!("[ocbmd] setup: link {id} sent what a set-up session does not carry (ch {ch:#06x}); closed");
                return false;
            }
        };
        let l = &mut self.wifi.links[idx];
        let mut f = Vec::with_capacity(p::HDR_LEN + answer.len());
        p::frame_into(&mut f, ch, p::F_SOM | p::F_EOM, l.seq, &answer);
        l.seq = l.seq.wrapping_add(1);
        l.to_host.as_mut().is_some_and(|o| o.write_all(&f).is_ok())
    }

    /// A finished set-up exchange becomes a set-up link: one at a time, and only while the window is open (the
    /// listener's own rule may lag a pass, and a set-up link must never outlive its window). Otherwise it is closed.
    fn setup_link(&mut self, a: wifi::Authed) {
        let id = a.id;
        if !self.setup.active() || self.wifi.links.iter().any(|l| l.setup) {
            eprintln!("[ocbmd] setup: link {id} closed: the window is over, or a set-up link is open already");
            return;
        }
        match wifi::start_link(a) {
            Ok(mut l) => {
                l.setup = true;
                self.wifi.links.push(l);
            }
            Err(e) => {
                eprintln!("[ocbmd] setup: link {id} could not start ({e})");
                self.setup.link_ended();
            }
        }
    }

    /// End the set-up window now (a USB host spoke, a host took the box, the set-up is done): the set-up network goes
    /// and every set-up link closes, whatever the window's phase.
    fn setup_end(&mut self, why: &str) {
        if self.setup.up() {
            eprintln!("[ocbmd] setup: {why}; the set-up network goes");
        }
        self.setup.code_off();
        self.setup.close();
        for l in self.wifi.links.iter().filter(|l| l.setup) {
            l.close();
        }
    }

    /// Each pass while the window waits or is open: its phase, and its links closed when it ends (a session in
    /// progress at its 10 minutes finishes first: Phase::Finishing).
    fn setup_tick(&mut self, now: Instant) {
        let quiet = !self.heard && self.wifi.via.is_none() && !self.present;
        let in_session = self.wifi.links.iter().any(|l| l.setup && !l.is_closed());
        if let Some(line) = self.setup.tick(now, quiet, in_session) {
            eprintln!("[ocbmd] setup: {line}");
            if self.setup.phase == setup::Phase::Over {
                self.setup_end("the window is over");
            }
        }
    }

    /// Each pass with a link, a set-up pending or a restart waiting: apply a stored MGMT_WIFI_LINK once due, close
    /// links past their limits, and restart when a restart waits for an idle box.
    fn wifi_tick(&mut self, now: Instant, direct_io: bool) {
        if self.wifi.pending.as_ref().is_some_and(|(at, _, _)| now >= *at) {
            let (_, came, before) = self.wifi.pending.take().expect("checked just above");
            self.wifi_apply(came, before, now, direct_io);
        }
        // A set-up link has TO_LINK from its exchange's end, all told (the driver compares the set-up code before its
        // MGMT_WIFI_LINK), whatever the window's state or the set-up network's; its first record within
        // FIRST_RECORD_WITHIN, and once that record opened its code goes on the adapter's Bluetooth.
        const _: () = assert!(setup::TO_LINK.as_secs() == 180 && setup::FIRST_RECORD_WITHIN.as_secs() == 6, "the lines below");
        let mut opened = None;
        for l in self.wifi.links.iter().filter(|l| l.setup && !l.is_closed()) {
            let age = now.saturating_duration_since(l.since);
            let why = if age >= setup::TO_LINK {
                "past its 180 s"
            } else if l.opened() {
                if self.setup.code_for != Some(l.id) && self.setup.up() {
                    opened = Some(l.id);
                }
                continue;
            } else if age >= setup::FIRST_RECORD_WITHIN {
                "no record in 6 s"
            } else {
                continue;
            };
            eprintln!("[ocbmd] setup: link {}: {why}; closed", l.id);
            l.close();
        }
        if let Some(id) = opened {
            self.setup.code_on(id);
        }
        for l in self.wifi.links.iter().filter(|l| !l.setup && !l.admitted && now.duration_since(l.since) >= wifi::HELLO_WITHIN) {
            eprintln!("[ocbmd] wifi: link {} sent no HELLO in {} s; closed", l.id, wifi::HELLO_WITHIN.as_secs());
            l.close();
        }
        // A band change on trial whose time is up with no Wi-Fi host on the new band: back to the band before. Never with
        // a set-up still to apply (the file holds a newer one).
        if self.wifi.on && self.wifi.pending.is_none() && self.wifi.trial.is_some_and(|t| now.saturating_duration_since(t) >= wifi::BAND_TRIAL) {
            self.band_back(now);
        }
        // Mode `ap`: the AP is the head unit's network (wifi::ApKeep).
        if let Some(band) = self.wifi.conf.as_ref().and_then(|c| c.ap).filter(|_| self.wifi.on) {
            if let Some(verb) = self.wifi.apk.tick(now, band, setup::ap_up()) {
                setup::hal(verb);
            }
        }
        let quiet = self.last_frame.is_none_or(|t| now.saturating_duration_since(t) >= wifi::HOLD_SILENCE);
        if self.wifi.restart_when_idle && self.wifi.via.is_none() && !self.present && self.rearm_deadline.is_none() && quiet {
            eprintln!("[ocbmd] wifi: restarting now that no host holds the box (the transports start afresh)");
            self.mark_back_after_stop(); // a link set up over USB: this exit comes first after its host's CT_STOP
            if cfg!(test) {
                return; // the tests stop at the decision: the exit is the process's
            }
            clear_session_state_for_exit(INSTALL_MODE_FILE, start_install_finish);
            std::process::exit(0);
        }
        // A USB-only start whose USB host has left and USB is quiet: Wi-Fi hosts again, from ocbmd's next start.
        let at = self.back_at();
        if let Some(t) = at.filter(|t| now >= *t) {
            let quiet = now.saturating_duration_since(t) + wifi::HOLD_SILENCE;
            eprintln!("[ocbmd] wifi: USB host quiet for {} s: back to Wi-Fi hosts", quiet.as_secs());
            self.mark_back_after_stop();
            self.wifi.back = None;
            if cfg!(test) {
                return; // the tests stop at the decision: the exit is the process's
            }
            clear_session_state_for_exit(INSTALL_MODE_FILE, start_install_finish);
            std::process::exit(0);
        }
        // Where the driver keeps a read of the device until the host writes, the loop may sleep in that read past `at`:
        // an alarm a second after it ends the read (EINTR), and this tick runs. Set again when a frame moves `at`, and
        // cancelled once a host's HELLO or session comes, so it never lands in a session's reads.
        if at != self.wifi.wake {
            self.wifi.wake = at;
            if !cfg!(test) {
                quiet_alarm(at.map_or(0, |t| t.saturating_duration_since(now).as_secs() as u32 + 1));
            }
        }
    }

    /// A USB-only start with a link stored (wifi::Side::back: from the start until a host's HELLO or SUBSCRIBE, and
    /// from that host's CT_STOP): when it goes back to Wi-Fi hosts, wifi::HOLD_SILENCE after the later of that moment
    /// and USB's last frame. None while a host's session is up (presence, or its re-arm pending), in Wi-Fi mode, or
    /// with no link.
    fn back_at(&self) -> Option<Instant> {
        let since = self.wifi.back.filter(|_| !self.wifi.on && self.wifi.conf.is_some())?;
        if self.present || self.rearm_deadline.is_some() {
            return None;
        }
        Some(self.last_frame.map_or(since, |t| t.max(since)) + wifi::HOLD_SILENCE)
    }

    /// Just before an exit for the start that takes Wi-Fi hosts again (30 Nov 2026, the owner's decision): when this
    /// start's USB host ended its session with CT_STOP and has not come back (wifi::Side::back_stopped: the display
    /// off, Close app, Reset connection), that start begins no session without a host (wifi::BACK_AFTER_STOP_FLAG,
    /// [`Daemon::self_session_at_start`]). A USB host that never spoke in this start, or one whose heartbeat stopped,
    /// ended nothing: the next start's own session runs as at power-up.
    fn mark_back_after_stop(&self) {
        if self.wifi.back.is_some() && self.wifi.back_stopped {
            wifi::set_back_after_stop();
        }
    }

    /// The hotspot mode's keeper watch (wifi::KeeperWatch), each pass and in every start of ocbmd: an Instant's compare
    /// until a look is due; then the keeper's lock read, no fork, and with none running (or one stopping) one started on
    /// a thread. Never with a set-up still to apply (its restart comes).
    fn keeper_tick(&mut self, now: Instant) {
        let hotspot = self.wifi.pending.is_none() && self.wifi.conf.as_ref().is_some_and(|c| c.ap.is_none() && !c.ssid.is_empty());
        if !self.wifi.kw.due(now, hotspot) {
            return;
        }
        // btd's fallback (its link_fallback.rs): the hotspot link given up for this boot. No keeper is started until a
        // host's CT_STOP or a new link set-up removes the flag; one still running stops itself at its next pass. With
        // no host attached in wifi::LAPSE from the flag's time it lapses: ended here as a CT_STOP ends it (3 Dec 2026).
        if let Some(flag) = wifi::fallback_since(&self.wifi.keeper) {
            if self.wifi.kw.parked_at(now) {
                eprintln!(
                    "[ocbmd] wifi: the hotspot link is given up for this boot (btd's fallback: a phone did not join the AP \
                     on the link's channel): no station keeper until a host's CT_STOP or a new link set-up, or {} s \
                     with no host attached",
                    wifi::LAPSE.as_secs()
                );
            }
            let (wall, up) = (std::time::SystemTime::now(), now.saturating_duration_since(self.wifi.started));
            // A host subscribed over USB holds it (the bridge's case). A Wi-Fi host subscribed from before the flag is
            // the one whose link the fallback cut (its subscription lingers until the heartbeat watchdog ends it):
            // only a CT_SUBSCRIBE while the flag stands holds it for Wi-Fi (the CT_SUBSCRIBE handler).
            let usb_host = self.subscribed && (!self.wifi.on || self.wifi.via == Some(Via::Usb));
            if usb_host && self.wifi.kw.hold(now, wall, up, flag) {
                eprintln!("[ocbmd] wifi: a host is subscribed over USB while btd's fallback stands: it stays");
            }
            if self.wifi.kw.lapse_due(now, wall, up, flag) {
                self.fallback_lapse();
            }
            return;
        }
        self.wifi.kw.parked = false;
        let running = matches!(wifi::keeper_at(&self.wifi.keeper), wifi::Keeper::Running(_));
        if !running && !std::path::Path::new(&self.wifi.keeper.script).exists() {
            eprintln!("[ocbmd] wifi: no {}: no station keeper on this adapter", self.wifi.keeper.script);
            self.wifi.kw.off = true;
            return;
        }
        self.wifi.kw.seen(now, running);
        if !running {
            wifi::keeper_ensure(self.wifi.keeper.clone());
        }
    }

    /// btd's fallback stood wifi::LAPSE from its flag's time with no host attached (wifi::KeeperWatch::lapse_due): a
    /// Carlink with no USB bridge reaches the adapter only over the hotspot link the fallback cut, and could never send
    /// the CT_STOP that ends it. Ended here as a host's CT_STOP ends it (the flag removed, a keeper started: the
    /// station goes back to the hotspot), its lapse marked first, so btd gives the link up no more this boot. With no
    /// marker written the fallback stays, as before.
    fn fallback_lapse(&mut self) {
        if let Err(e) = wifi::lapsed_mark(&self.wifi.keeper) {
            eprintln!(
                "[ocbmd] wifi: btd's fallback stood {} s with no host attached, but its lapse could not be marked \
                 ({e}): the fallback stays",
                wifi::LAPSE.as_secs()
            );
            return;
        }
        let why = format!(
            "no host attached in the {} s since btd gave the link up: it lapses, and btd gives the link up no more \
             this boot",
            wifi::LAPSE.as_secs()
        );
        if wifi::fallback_clear(&self.wifi.keeper, &why) {
            wifi::keeper_ensure(self.wifi.keeper.clone());
        }
    }

    /// Apply the link as stored: start or stop taking Wi-Fi hosts, hand the listener a new key, restart the station
    /// keeper for a new hotspot; and when the request came over a Wi-Fi link that the change cuts (a new key, a new
    /// hotspot, a new mode or band, the link removed), close that link: its host reconnects. Mode `ap` (v2): the
    /// listener takes the AP's address, and a new mode or band restarts the AP on the band at once (wifi::ApKeep). A
    /// band change on trial starts its wifi::BAND_TRIAL now (a band that moved again starts it afresh); the band before
    /// asked again, the hotspot mode set up, or the link removed, ends it.
    fn wifi_apply(&mut self, came: Option<Via>, before: Option<wifi::LinkConf>, now: Instant, direct_io: bool) {
        // A new link set-up asks for the link again: btd's fallback for this boot is over (as at a host's CT_STOP), and
        // one that lapsed this boot no longer keeps btd from giving the link up again (the driver changed something).
        let unparked = wifi::fallback_clear(&self.wifi.keeper, "a new link set-up");
        wifi::lapsed_clear(&self.wifi.keeper, "a new link set-up");
        let mut keeper_restarted = false;
        let conf = wifi::read_link_conf(wifi::LINK_FILE);
        let key_changed = before.as_ref().map(|c| &c.key) != conf.as_ref().map(|c| &c.key);
        let hotspot_changed = before.as_ref().map(|c| (&c.ssid, &c.psk)) != conf.as_ref().map(|c| (&c.ssid, &c.psk));
        let (was_ap, ap) = (before.as_ref().and_then(|c| c.ap), conf.as_ref().and_then(|c| c.ap));
        // The mode or mode ap's band (a band change is one too: the AP restarts on it).
        let moved = was_ap != ap;
        let had_hotspot = before.as_ref().is_some_and(|c| !c.ssid.is_empty());
        self.wifi.conf = conf.clone();
        if let Some(s) = self.wifi.shared.as_ref() {
            s.ap.store(ap.is_some(), std::sync::atomic::Ordering::Release);
        }
        self.wifi.apk.restart = ap.is_some() && (self.wifi.apk.restart || moved); // one still due stays due
        // Out of mode `ap` (the hotspot mode, or the link removed) with no host's session up: the AP goes as after a
        // session (the seam no longer keeps it); with one up, at that session's end.
        if was_ap.is_some() && ap.is_none() && !self.present {
            setup::hal("wifi_ap_off");
        }
        match &conf {
            None => {
                if self.wifi.on {
                    if matches!(self.wifi.via, Some(Via::Wifi(_))) {
                        self.release_box("the link was removed");
                    }
                    self.wifi.stop();
                    if self.wifi.via.is_none() {
                        // USB's output back as the loop's, for good: 2.7.1's daemon.
                        if let Some(u) = self.wifi.usb_out.take() {
                            self.acc = u;
                        }
                    }
                    if self.wifi.usb_direct {
                        self.wifi.restart_when_idle = true;
                    }
                }
                let _ = std::fs::remove_file(SESSION_CFG_FILE);
                eprintln!("[ocbmd] wifi: the link is removed: USB only from now on");
            }
            Some(c) => {
                if self.wifi.on {
                    if key_changed {
                        if let Some(s) = self.wifi.shared.as_ref() {
                            s.set_key(Some(c.key.clone()));
                        }
                        eprintln!("[ocbmd] wifi: the listener takes the new link key from now on");
                    }
                } else if direct_io && came == Some(Via::Usb) {
                    // This driver serializes reads and writes, and this USB host's session runs on the loop's own
                    // reads of it: a Wi-Fi host would stall whenever the USB host is silent, the loop asleep in
                    // acc_read (the review of 24 Nov, G). The listener starts with ocbmd's next start instead, once
                    // this host has gone quiet.
                    self.wifi.restart_when_idle = true;
                    eprintln!("[ocbmd] wifi: set up over USB on a driver that serializes reads and writes: Wi-Fi hosts from the next start, once this USB host is quiet");
                } else {
                    match self.wifi.start(c) {
                        Ok(()) if came != Some(Via::Usb) => {
                            // Set up over the set-up network (M3): its link closes below. Nobody holds the box: the
                            // output goes to the sink and USB's waits aside, as at a Wi-Fi-mode start (on a reader-only
                            // start, usb_direct, there is none: a USB host restarts ocbmd).
                            if !self.wifi.usb_direct {
                                self.wifi.usb_out = Some(std::mem::replace(&mut self.acc, wifi::sink()));
                            }
                            eprintln!("[ocbmd] wifi: set up over the set-up network: taking Wi-Fi hosts from now on");
                        }
                        Ok(()) => {
                            // Set up over USB: that host holds the box, its session carries on beside the listener.
                            self.wifi.via = Some(Via::Usb);
                            self.wifi.last_host_frame = Some(now);
                            eprintln!("[ocbmd] wifi: taking Wi-Fi hosts from now on, beside this USB session");
                        }
                        Err(e) => eprintln!("[ocbmd] wifi: the listener could not start ({e}); USB only"),
                    }
                }
                // A keeper for a hotspot that came, changed or went (mode `ap` has none: it stops one there was). The
                // restart starts one for the link as stored when it runs, so set-ups in quick succession end on the last.
                if hotspot_changed && (had_hotspot || !c.ssid.is_empty()) {
                    wifi::keeper_restart(self.wifi.keeper.clone());
                    keeper_restarted = true;
                }
            }
        }
        if conf.is_none() && had_hotspot {
            wifi::keeper_restart(self.wifi.keeper.clone());
            keeper_restarted = true;
        }
        // The same hotspot set up again after btd's fallback: no restart above, so a keeper for it now (none for no
        // hotspot or mode ap: keeper_ensure looks at the link as stored).
        if unparked && !keeper_restarted {
            wifi::keeper_ensure(self.wifi.keeper.clone());
        }
        // The band's trial, where this start takes Wi-Fi hosts (a USB-only start on a serializing driver takes none: its
        // next start gives the trial its whole time, wifi::Side::resume_trial).
        self.wifi.trial = match conf.as_ref().and_then(|c| c.ap.zip(c.band_prev)) {
            Some((b, prev)) if self.wifi.on && (moved || self.wifi.trial.is_none()) => {
                eprintln!(
                    "[ocbmd] wifi: mode ap: the band moved to {} GHz: on trial, back to {} GHz in {} s unless a Wi-Fi host \
                     links on {} GHz",
                    b.name(),
                    prev.name(),
                    wifi::BAND_TRIAL.as_secs(),
                    b.name()
                );
                Some(now)
            }
            Some(_) if self.wifi.on => self.wifi.trial,
            Some((b, _)) => {
                if moved {
                    eprintln!("[ocbmd] wifi: mode ap: the band moved to {} GHz: on trial from ocbmd's next start (this one takes no Wi-Fi host)", b.name());
                }
                None
            }
            None => {
                if self.wifi.trial.is_some() {
                    let why = match conf.as_ref() {
                        None => "the link removed",
                        Some(c) if c.ap.is_none() => "the hotspot mode set up",
                        Some(_) => "the band before asked again",
                    };
                    eprintln!("[ocbmd] wifi: mode ap: the band's trial ends ({why})");
                }
                None
            }
        };
        // M3: one set-up a window: it ends now, its link with it.
        if std::mem::take(&mut self.setup.linked) {
            self.setup_end("done");
        }
        if let Some(Via::Wifi(id)) = came {
            if conf.is_none() || key_changed || hotspot_changed || moved {
                if let Some(i) = self.wifi.link_index(id) {
                    eprintln!("[ocbmd] wifi: link {id} closed after its own set-up changed it; its host reconnects");
                    self.wifi.links[i].close();
                }
            }
        }
    }

    /// The link as this process holds it, when the file still holds the same (a stick's OCBM_WIFI_RESET, say, removes it
    /// under ocbmd): what the trial may rewrite. None otherwise, said.
    fn link_unchanged(&self, what: &str) -> Option<wifi::LinkConf> {
        let c = self.wifi.conf.clone()?;
        if wifi::read_link_conf(wifi::LINK_FILE).as_ref() != Some(&c) {
            eprintln!("[ocbmd] wifi: mode ap: {what}: the link file changed under this start; left as it is");
            return None;
        }
        Some(c)
    }

    /// The band's trial is up (wifi::BAND_TRIAL) with no Wi-Fi host on the new band: back to the band before, on flash
    /// first, one line said; the AP moves to it by wifi::ApKeep's rule for an AP of another band, once no phone's CarPlay
    /// session uses it (`back`), so a phone projecting over USB, or the adapter's own session, is not cut for it. A file
    /// that could not be written is tried again after another trial's time.
    fn band_back(&mut self, now: Instant) {
        self.wifi.trial = None;
        let Some(c) = self.link_unchanged("the band's trial is up") else { return };
        let Some((band, prev)) = c.ap.zip(c.band_prev) else { return };
        let back = wifi::LinkConf::on_ap(c.key.clone(), prev, None);
        match wifi::store(Some(&back), wifi::LINK_FILE) {
            Ok(()) => {
                eprintln!(
                    "[ocbmd] wifi: mode ap: no Wi-Fi host linked on {} GHz within {} s of the band's change: back to {} GHz \
                     (the AP moves once no phone's CarPlay session uses it)",
                    band.name(),
                    wifi::BAND_TRIAL.as_secs(),
                    prev.name()
                );
                self.wifi.conf = Some(back);
                self.wifi.apk.back = true;
            }
            Err(e) => {
                eprintln!("[ocbmd] wifi: mode ap: back to {} GHz not stored ({e}); tried again in {} s", prev.name(), wifi::BAND_TRIAL.as_secs());
                self.wifi.trial = Some(now);
            }
        }
    }

    /// A Wi-Fi host completed the OCBW handshake (the loop's, for each link the listener hands over): a band change on
    /// trial is kept when the AP runs the new band (wifi::ap_runs: a handshake on the band before, the AP not moved yet,
    /// keeps nothing), the band before forgotten, said once. Never with a set-up still to apply.
    fn wifi_band_heard(&mut self) {
        let on_trial = |c: &wifi::LinkConf| c.ap.filter(|_| c.band_prev.is_some()).is_some_and(wifi::ap_runs);
        if self.wifi.pending.is_some() || !self.wifi.conf.as_ref().is_some_and(on_trial) {
            return;
        }
        let Some(c) = self.link_unchanged("a Wi-Fi host linked") else { return };
        let kept = wifi::LinkConf { band_prev: None, ..c.clone() };
        if let Err(e) = wifi::store(Some(&kept), wifi::LINK_FILE) {
            eprintln!("[ocbmd] wifi: mode ap: the kept band not stored ({e}); kept for this start");
        }
        eprintln!(
            "[ocbmd] wifi: mode ap: a Wi-Fi host linked on {} GHz: the band is kept ({} GHz forgotten)",
            kept.ap.map_or("?", wifi::Band::name),
            c.band_prev.map_or("?", wifi::Band::name)
        );
        self.wifi.conf = Some(kept);
        self.wifi.trial = None;
    }
}

/// Keep `cfg` as the next self-started session's config, on flash only when it changed.
fn keep_session_cfg(cfg: &[u8]) {
    if cfg.is_empty() || std::fs::read(SESSION_CFG_FILE).is_ok_and(|kept| kept == cfg) {
        return;
    }
    let tmp = format!("{SESSION_CFG_FILE}.tmp");
    if std::fs::write(&tmp, cfg).and_then(|_| std::fs::rename(&tmp, SESSION_CFG_FILE)).is_err() {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("[ocbmd] wifi: could not keep the session config for the next start");
    }
}

/// M2: whether this start may begin a session with no host (the link set up, no switch off, none ended this boot).
fn self_start_wanted() -> bool {
    if std::path::Path::new(SELF_OVER_FILE).exists() {
        return false;
    }
    if std::path::Path::new(SELF_OFF_FILE).exists() {
        eprintln!("[ocbmd] wifi: no session without a host ({SELF_OFF_FILE}): the adapter waits for a host");
        return false;
    }
    if let Some((_, f)) = box_common::bench_switch("wifi_selfstart_off") {
        eprintln!("[ocbmd] [bench] wifi: no session without a host ({f})");
        return false;
    }
    true
}

/// M2, the session this adapter starts by itself (Wi-Fi mode).
impl Daemon {
    /// At ocbmd's start in Wi-Fi mode: the session with no host starts now ([`Daemon::self_session_start`]), save at the
    /// start a USB-only start went back to Wi-Fi hosts with after its USB host's CT_STOP (`after_stop`,
    /// wifi::BACK_AFTER_STOP_FLAG; the owner's decision of 30 Nov 2026). That host ended its session (the display off,
    /// Close app, Reset connection), so no phone is paged into CarPlay with nobody watching for up to SELF_FIRST_WAIT:
    /// Bluetooth stays as between sessions, and a host's SUBSCRIBE starts that host's session, as with M2 switched off.
    /// The boot's M2 is not spent (no SELF_OVER_FILE): a later start's runs as before.
    fn self_session_at_start(&mut self, after_stop: bool, now: Instant) {
        if !self.wifi.on {
            return;
        }
        if after_stop {
            eprintln!(
                "[ocbmd] wifi: back to Wi-Fi hosts after the USB host's CT_STOP: no session without a host this start \
                 (no phone paged); the adapter waits for a host"
            );
        } else if self_start_wanted() {
            self.self_session_start(now);
        }
    }

    /// Start the CarPlay session with no host: the kept config landed for carplayd and the supervisor, and presence
    /// raised as a host's SUBSCRIBE raises it, so the supervisor's own session start runs (Bluetooth, the bonded phones
    /// paged, the AP, carplayd). The connect timeline's origin is this moment.
    fn self_session_start(&mut self, now: Instant) {
        let cfg = std::fs::read(SESSION_CFG_FILE).unwrap_or_default();
        if cfg_wireless_off(&cfg) {
            eprintln!("[ocbmd] wifi: the kept config says wireless: false; no session without a host");
            return;
        }
        self.cfg = cfg.clone();
        if cfg.is_empty() {
            clear_cfg_file();
        } else {
            write_cfg_file(&self.cfg);
        }
        eprintln!(
            "[ocbmd] wifi: starting the CarPlay session with no host (Bluetooth up, the bonded phones paged, the video parked until a host attaches; {} B config kept)",
            cfg.len()
        );
        self.selfs = Some(SelfSession { started: now, cfg, attached: false, left: None, moved: false, looked: None });
        wifi::set_parked(true);
        self.set_present(true);
    }

    /// The attached host left a self-started session: the session goes on, parked, and the host's own state goes (as
    /// `go_idle` drops it): its subscription, its latches, its radio inhibit, its mic and input seams, its log stream.
    fn self_session_host_left(&mut self, why: &str, notify_host: bool) {
        if notify_host {
            self.send(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SESSION_EVENT, p::SEV_HOST_GONE]);
        }
        self.subscribed = false;
        self.host_replaced = false;
        self.host_reattached = false;
        self.rekey_av = false;
        self.attach_live = false;
        let _ = std::fs::remove_file(RADIO_OFF_FLAG);
        self.mic_sock = None;
        self.mic_rx.clear();
        self.mic_uplink_on = false;
        self.input_sock = None;
        self.log_reset();
        if let Some(ss) = self.selfs.as_mut() {
            ss.attached = false;
            ss.left = Some(Instant::now());
            wifi::set_parked(true);
        }
        eprintln!(
            "[ocbmd] wifi: the host left ({why}); the CarPlay session goes on, parked, {} s for a host to attach",
            SELF_HOLD.as_secs()
        );
    }

    /// End a self-started session no host came to in time: presence drops (the supervisor's complete teardown lets the
    /// phone go), and none starts again this boot; a host's arrival is then today's session start.
    ///
    /// ADDENDUM 9 (the hotspot mode): one radio, so while the AP runs on one channel and the hotspot is on another the
    /// station never joins and no Wi-Fi host can reach the adapter. When the keeper says two looks in a row heard the
    /// hotspot on a channel an AP may use and the AP is elsewhere (`elsewhere=`), a session with no host attached starts
    /// again, once: presence dips (the supervisor's re-arm, as for a host with another config), the AP goes down, and
    /// its next start takes the hotspot's channel (radio_ap_up.sh). The phone leaves CarPlay and comes back, about a
    /// cold start; nobody watches a parked session. A session a host is attached to is never moved (ADDENDUM 6). Mode
    /// `ap` has no keeper, so no such word.
    fn self_session_tick(&mut self, now: Instant) {
        let Some(ss) = self.selfs.as_mut() else { return };
        if ss.attached {
            return;
        }
        if !ss.moved && ss.looked.is_none_or(|t| now.duration_since(t) >= SELF_MOVE_LOOK) {
            ss.looked = Some(now);
            let now_s = box_common::timeline::now_ms().unwrap_or(0) / 1000;
            let text = std::fs::read_to_string(wifi::STA_STATE).unwrap_or_default();
            if let Some(ch) = wifi::elsewhere(&text, now_s, SELF_MOVE_FRESH) {
                (ss.moved, ss.started, ss.left) = (true, now, None);
                let ap = wifi::ap_channel(&wifi::ap_conf_text(wifi::AP_SESSION_CONF, wifi::HOSTAPD_CONF));
                eprintln!(
                    "[ocbmd] wifi: the hotspot is heard on channel {ch}, the AP runs on {ap}: no Wi-Fi host can \
                     reach the adapter; the session with no host starts again on {ch} (once)"
                );
                self.rearm_presence_silently();
                return;
            }
        }
        let Some(ss) = self.selfs.as_ref() else { return };
        let (since, wait, why) = match ss.left {
            Some(t) => (t, SELF_HOLD, "no host came back"),
            None => (ss.started, SELF_FIRST_WAIT, "no host attached"),
        };
        if now.duration_since(since) < wait {
            return;
        }
        eprintln!(
            "[ocbmd] wifi: ending the CarPlay session this adapter started: {why} in {} s; the adapter waits for a host",
            wait.as_secs()
        );
        self.selfs = None;
        wifi::set_parked(false);
        let _ = std::fs::write(SELF_OVER_FILE, b"1\n");
        self.go_idle(false);
    }
}

/// Singleton lock file. `ocbm_boot.sh` starts ocbmd directly AND inittab respawns `run_ocbmd.sh`,
/// whose one-shot `pgrep` guard races the first instance's fork — so two ocbmd really can coexist,
/// both reading `/dev/usb_accessory`, and the loser comes up with a healthy control plane but zero
/// A/V listeners (the ports are already bound). That presents as "link fine, MFi fine, console
/// fine, no video", which is why it survived so long.
const PID_LOCK_FILE: &str = "/tmp/ocbmd.pid";

/// `flock(LOCK_EX|LOCK_NB)` `path`, then write our pid into it.
///
/// The returned fd MUST be held for the process lifetime: the lock lives on the open file
/// description, so closing it releases the lock while we are still running. `ErrorKind::WouldBlock`
/// means another live instance holds it.
fn acquire_pid_lock(path: &str) -> std::io::Result<RawFd> {
    let cpath = std::ffi::CString::new(path)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC,
            0o644,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    // Truncate first: a shorter pid written over a longer one would otherwise leave the previous
    // holder's trailing digits behind, and this file is meant to be readable by a shell supervisor.
    let s = format!("{}\n", std::process::id());
    unsafe {
        libc::ftruncate(fd, 0);
        let _ = libc::write(fd, s.as_ptr() as *const libc::c_void, s.len());
    }
    Ok(fd)
}

/// Liveness stamp for the supervisor.
///
/// CONTRACT: mtime older than 15 s while the accessory is configured ⇒ ocbmd is wedged;
/// `session_supervisor.sh` escalates (a separate change ships that). Absent = ocbmd is not running,
/// which the supervisor already detects via [`PID_LOCK_FILE`] and handles differently.
///
/// It exists because the hang this file's [`BtProbe`] fixes had NO outward symptom the supervisor
/// could see: the process was alive and holding its pid lock, `/tmp/host_present` still read 1, and
/// it never exited, so nothing respawned it for >5 minutes. A pid is not liveness.
#[cfg(not(test))]
const ALIVE_FILE: &str = "/tmp/ocbmd_alive";
/// A test runs the transport-loss exits' cleanup, which deletes this file: under the real name a
/// `cargo test` on the box would make a live ocbmd look gone to the supervisor.
#[cfg(test)]
const ALIVE_FILE: &str = "/tmp/ocbmd_selftest_alive";

/// Rate limit on [`touch_alive_file`]: the dispatch loop wakes thousands of times/sec during A/V and
/// the supervisor polls at ~1 Hz, so more than 1 Hz here is pure syscall overhead.
const ALIVE_TOUCH_INTERVAL: Duration = Duration::from_secs(1);

/// Set `ALIVE_FILE`'s mtime to now. One `utimensat` with a NULL `times` — no open, no write, no
/// buffer, and no `time_t` to get wrong on 32-bit musl (the kernel supplies the timestamp).
fn touch_alive_file() {
    if let Ok(c) = std::ffi::CString::new(ALIVE_FILE) {
        unsafe {
            libc::utimensat(libc::AT_FDCWD, c.as_ptr(), std::ptr::null(), 0);
        }
    }
}

/// Clear the session state a departed host owns, on the transport-death exit paths.
///
/// Those paths `exit(1)` immediately, and startup was the ONLY place that cleared these files — so
/// on a box whose supervisor does not respawn ocbmd, `/tmp/host_present` stayed at 1 forever and the
/// supervisor believed a host was attached with nothing left to talk to. Replays exactly the pure
/// file effects `go_idle` and `main()`'s startup perform; the `SEV_HOST_GONE` frame is deliberately
/// NOT sent, because the accessory fd that would carry it is precisely what just died.
///
/// It also replays `go_idle`'s last step, the one-file install's finish: without it a confirmed
/// adapter whose USB link dropped kept stock until its next start (the dev adapter, 31 Oct: the
/// emulator stopped, ocbmd exited here, and the respawned ocbmd had no session to end). The finish
/// starts last, once the presence flag reads 0, because its grace ends at once on a 1. The callers
/// pass `INSTALL_MODE_FILE` and `start_install_finish`; they are parameters so a test can watch that.
fn clear_session_state_for_exit(mode_file: &str, start_finish: impl FnOnce()) {
    write_flag_atomic(HOST_PRESENT_FLAG, false);
    clear_cfg_file();
    let _ = std::fs::remove_file(RADIO_OFF_FLAG);
    // These paths exit on purpose, for respawn — the supervisor must read "gone", not "wedged".
    // Only reached after the file was created; the earlier exits (duplicate instance, ACC_DEV,
    // required listener) must NOT remove it, one of them because a LIVE instance owns it.
    let _ = std::fs::remove_file(ALIVE_FILE);
    finish_if_confirmed(mode_file, start_finish);
}

/// The accessory as the poll loop sees it ([`start_acc_relay`]).
struct AccRelay {
    /// What the host sent: the reader thread's pipe, non-blocking (EOF = that thread ended), or under
    /// [`AccIo::Direct`] the device itself.
    from_host: File,
    /// Frames for the host: the writer thread's pipe, non-blocking (POLLERR = that thread ended), or the device.
    to_host: File,
}

/// Read and write the accessory on two threads of their own, each through a pipe, so the poll loop
/// never waits on the USB link.
///
/// This kernel's accessory function (`g_android_accessory`, kernel 3.14) blocks in `acc_read` until the
/// host writes and in `acc_write` until the host reads, O_NONBLOCK or not, and its `_acc_poll` calls the
/// device readable and writable whenever it is up. So the loop, told the fd was ready, sat inside one of
/// the two (bench 2026-11-02): idle with no host app it slept in `acc_read` (wchan) until the supervisor
/// took it for wedged and restarted it, once a minute for an hour; in a CarPlay session a host that
/// stopped reading for a moment left it in `acc_write` (dmesg: the last line before each gap), reading
/// no heartbeat, and the host called the link dead: three 19 s stalls in 40 minutes. A pipe has a real
/// poll and a real O_NONBLOCK, so the queues, the read gate, the backpressure and
/// [`Daemon::wait_acc_writable`] now work as they were written to. Bytes keep their order: one thread
/// per direction, and the loop alone writes the output pipe, a whole frame at a time or the rest of one.
///
/// A relay thread whose read or write of the device fails ends and closes its end of the pipe; the loop
/// sees EOF or POLLERR and exits for a fresh fd, as it did on the device's own hangup.
///
/// Not every unit's driver allows this: see [`AccIo::Direct`]. The returned [`WriterWatch`] is what
/// [`SerialCheck`] reads to tell.
fn start_acc_relay(dev: File) -> std::io::Result<(AccRelay, std::sync::Arc<WriterWatch>)> {
    let dev = std::sync::Arc::new(dev);
    let watch = std::sync::Arc::new(WriterWatch::default());
    let (from_host, host_bytes) = cloexec_pipe()?;
    let (frames, to_host) = cloexec_pipe()?;
    set_nonblocking(&from_host);
    set_nonblocking(&to_host);
    let reader = dev.clone();
    let reads = watch.clone();
    std::thread::Builder::new()
        .name("acc-read".into())
        .stack_size(RELAY_STACK)
        // ≤ 16 KiB a read: the driver's request size.
        .spawn(move || {
            let why = relay(Counted { dev: &reader, watch: &reads }, host_bytes, 16 * 1024);
            eprintln!("[ocbmd] accessory reader stopped: {why}");
        })?;
    let writer = dev.clone();
    let writes = watch.clone();
    std::thread::Builder::new()
        .name("acc-write".into())
        .stack_size(RELAY_STACK)
        .spawn(move || {
            writes.tid.store(current_tid(), Ordering::Release);
            let why = relay(frames, Watched { dev: &writer, watch: &writes }, p::HDR_LEN + p::MAX_PAYLOAD);
            eprintln!("[ocbmd] accessory writer stopped: {why}");
        })?;
    Ok((AccRelay { from_host, to_host }, watch))
}

/// Read the accessory on a thread of its own and never write it: the Wi-Fi link's way with a driver that serializes
/// reads and writes ([`AccIo::Direct`]), whose parked reader would keep any writer out. The loop then serves Wi-Fi
/// hosts; a USB host's HELLO, or its frames that keep coming, restart ocbmd for one plain USB start
/// (`Daemon::usb_host_on_reader_only`), and any other USB frame is set aside.
///
/// That thread is USB's only ear on such a start, and its read is issued afresh ([`usb_listen`]): every [`USB_REARM`]
/// the loop ends it ([`usb_rearm`]), and the device is opened again; after a read that failed, a second later. One read
/// parked from ocbmd's start was never completed after Wi-Fi hosts (ADDENDUM 7 of the Wi-Fi link plan, 24 Nov); 2.7.1's
/// single loop got a fresh one at each exit for respawn and each restart the supervisor made of an idle ocbmd.
fn start_acc_reader(
    dev: File,
    open: impl FnMut() -> std::io::Result<File> + Send + 'static,
) -> std::io::Result<(File, std::thread::JoinHandle<()>)> {
    let (from_host, host_bytes) = cloexec_pipe()?;
    set_nonblocking(&from_host);
    rearm_signal_install();
    let h = std::thread::Builder::new()
        .name("acc-read".into())
        .stack_size(RELAY_STACK)
        .spawn(move || {
            let why = usb_listen(dev, host_bytes, open);
            eprintln!("[ocbmd] accessory reader stopped: {why}");
        })?;
    Ok((from_host, h))
}

/// How often the loop issues the reader-only start's USB read afresh ([`usb_rearm`]): well inside the 20 s Carlink
/// sends HELLOs for (500 ms apart for 15 s), so a read the driver will not complete is replaced while a host asks.
const USB_REARM: Duration = Duration::from_secs(10);
/// The re-arm's signal. Nothing in or around ocbmd sends it; its handler does nothing and is installed without
/// SA_RESTART, so a read it lands in returns EINTR. SIGALRM gets the same handler: a USB-only start's [`quiet_alarm`].
const REARM_SIGNAL: libc::c_int = libc::SIGUSR2;

extern "C" fn rearm_noop(_: libc::c_int) {}

fn rearm_signal_install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a zeroed sigaction with a handler that does nothing; no flags, an empty mask.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = rearm_noop as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            for sig in [REARM_SIGNAL, libc::SIGALRM] {
                libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    });
}

/// A USB-only start's wake (Daemon::wifi_tick): SIGALRM `secs` from now, 0 none. The loop's own read of the device
/// waits for the host on a driver like the dev adapter's (docs/carplay/00_ARCHITECTURE.md); the signal ends it, as the
/// re-arm ends the reader-only start's. Set only while USB's host is away, so it never lands in a session's reads.
fn quiet_alarm(secs: u32) {
    rearm_signal_install();
    // SAFETY: alarm(2) takes a count; the handler above is installed first (SIGALRM's default ends the process).
    unsafe { libc::alarm(secs) };
}

/// End the read the reader-only start's USB reader is parked in: it opens the device afresh ([`usb_listen`]). A signal
/// that lands between two reads is lost; the next comes [`USB_REARM`] later.
fn usb_rearm(reader: &std::thread::JoinHandle<()>) {
    use std::os::unix::thread::JoinHandleExt;
    // SAFETY: the handler is installed (start_acc_reader), and the thread is not joined, so its handle is valid.
    unsafe { libc::pthread_kill(reader.as_pthread_t() as libc::pthread_t, REARM_SIGNAL) };
}

/// The reader-only start's USB reader: `dev` into `host_bytes`, for as long as the loop holds the pipe's other end. A
/// read the re-arm ends is followed by a fresh `open()` at once; any other end of a read (a gadget torn down or reset)
/// by one a second later, said once; so USB is never left unread while the process runs. After the first read that
/// failed, the first frame header to follow is said once a start, its channel and sequence number only: a frame left
/// over from before the start can be told from a new host's (1 Dec 2026).
fn usb_listen(mut dev: File, mut host_bytes: File, mut open: impl FnMut() -> std::io::Result<File>) -> String {
    let mut buf = vec![0u8; 16 * 1024];
    let mut said = false;
    // Looking for that header: the bytes looked through ([`first_header`]); `looked` once this start has begun to.
    let (mut look, mut looked): (Option<Vec<u8>>, bool) = (None, false);
    loop {
        let failed = loop {
            match (&dev).read(&mut buf) {
                Ok(0) => break Some("end of stream".to_string()),
                Ok(n) => {
                    if let Some((ch, seq)) = look.as_mut().and_then(|seen| first_header(seen, &buf[..n])) {
                        eprintln!("[ocbmd] wifi: USB's first frame after the read that failed: ch {ch:#06x}, seq {seq}");
                        look = None;
                    }
                    if let Err(e) = host_bytes.write_all(&buf[..n]) {
                        return format!("write failed: {e}");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => break None,
                Err(e) => break Some(format!("read failed: {e}")),
            }
        };
        drop(dev); // closed before the open: the device takes one opener at a time
        let mut pfd = libc::pollfd { fd: host_bytes.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
        // SAFETY: one valid pollfd, no wait: has the loop's end of the pipe gone?
        if unsafe { libc::poll(&mut pfd, 1, 0) } > 0 && pfd.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            return "the loop's end closed".to_string();
        }
        match failed {
            None => said = false,
            Some(why) => {
                if !std::mem::replace(&mut said, true) {
                    eprintln!("[ocbmd] wifi: USB's read ended ({why}); the accessory is opened again each second");
                }
                if !std::mem::replace(&mut looked, true) {
                    look = Some(Vec::new());
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        dev = loop {
            match open() {
                Ok(d) => break d,
                Err(e) => {
                    if !std::mem::replace(&mut said, true) {
                        eprintln!("[ocbmd] wifi: the accessory could not be opened again ({e}); trying each second");
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        };
    }
}

/// The first whole frame header in what USB's reader has looked through: `seen` (at most a header's worth kept from
/// earlier reads), then `more`. Its channel and sequence number; no payload is looked at. None: none yet, and `seen`
/// keeps the bytes a header could begin in.
fn first_header(seen: &mut Vec<u8>, more: &[u8]) -> Option<(u16, u32)> {
    seen.extend_from_slice(more);
    let found = seen.windows(p::HDR_LEN).find_map(p::Header::parse);
    if found.is_none() {
        seen.drain(..seen.len().saturating_sub(p::HDR_LEN - 1));
    }
    found.map(|h| (h.channel, h.seq))
}

/// How ocbmd reads and writes the accessory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccIo {
    /// Two relay threads ([`start_acc_relay`]): for a driver that blocks both ways but lets a read and a
    /// write run at once, the dev adapter's.
    Relay,
    /// The poll loop itself, one call at a time, as up to e9bb7c8: for a driver that serializes them.
    /// The truck adapter's `g_android_accessory` (2 Nov) takes one mutex in `acc_read` and holds it across
    /// the wait for host data, and `acc_write` takes the same mutex first; with the relay threads the
    /// parked reader kept the writer out for good, and ocbmd never answered a HELLO. The single loop ran
    /// on that unit from 18 Oct to 2 Nov.
    Direct,
}

impl AccIo {
    /// `OCBMD_ACC_IO=direct|relay` (a bench lever) decides; otherwise Direct once [`SerialCheck`] has found
    /// this unit's driver serializes (`flagged`, from [`ACC_DIRECT_FLAG`]), else Relay.
    fn choose(
        lever: Option<&str>,
        flagged: bool,
    ) -> AccIo {
        match lever.map(str::trim) {
            Some("direct") => AccIo::Direct,
            Some("relay") => AccIo::Relay,
            _ if flagged => AccIo::Direct,
            _ => AccIo::Relay,
        }
    }
}

/// Set, on flash, when this unit's driver serializes reads and writes ([`AccIo::Direct`]); later starts
/// go straight to Direct. A revert to stock keeps it; a stock restore takes /etc/ocbm away whole, and
/// the first start after that goes through the restart again ([`host_frames_on_record`]). If flash
/// refuses it, [`ACC_DIRECT_TMP_FLAG`] holds it until the next power-off.
#[cfg(not(test))]
const ACC_DIRECT_FLAG: &str = "/etc/ocbm/acc_direct_io";
#[cfg(test)]
const ACC_DIRECT_FLAG: &str = "/tmp/ocbmd_selftest_acc_direct_io";
#[cfg(not(test))]
const ACC_DIRECT_TMP_FLAG: &str = "/tmp/ocbmd_acc_direct_io";
#[cfg(test)]
const ACC_DIRECT_TMP_FLAG: &str = "/tmp/ocbmd_selftest_acc_direct_io_tmp";

/// Open the accessory for the poll loop in `mode`. Direct hands the device itself to the loop, as both
/// ends; Relay starts the threads and returns what [`SerialCheck`] watches.
fn start_acc_io(
    dev: File,
    mode: AccIo,
) -> std::io::Result<(AccRelay, Option<std::sync::Arc<WriterWatch>>)> {
    match mode {
        AccIo::Relay => start_acc_relay(dev).map(|(acc, watch)| (acc, Some(watch))),
        AccIo::Direct => {
            set_nonblocking(&dev);
            let from_host = dev.try_clone()?;
            Ok((AccRelay { from_host, to_host: dev }, None))
        }
    }
}

/// What the relay threads are doing, for [`SerialCheck`].
#[derive(Default)]
struct WriterWatch {
    /// The writer thread's kernel task id, once it runs (`/proc/self/task/<tid>/stat`).
    tid: AtomicI32,
    /// [`mono_ms`] when the device write under way began; 0 = none.
    busy_since: AtomicU64,
    /// The reader's count when that write began.
    reads_at_busy: AtomicU64,
    /// A device write has completed: this driver lets the writer through while a read waits.
    wrote: AtomicBool,
    /// Device reads that brought host bytes.
    reads: AtomicU64,
}

/// The reader thread's view of the device: counts each read that brought bytes.
struct Counted<'a> {
    dev: &'a File,
    watch: &'a WriterWatch,
}
impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let r = (&*self.dev).read(buf);
        if matches!(r, Ok(n) if n > 0) {
            self.watch.reads.fetch_add(1, Ordering::AcqRel);
        }
        r
    }
}

/// The writer thread's view of the device: marks each write while it is under way.
struct Watched<'a> {
    dev: &'a File,
    watch: &'a WriterWatch,
}
impl Write for Watched<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.watch.reads_at_busy.store(self.watch.reads.load(Ordering::Acquire), Ordering::Release);
        self.watch.busy_since.store(mono_ms(), Ordering::Release);
        let r = (&*self.dev).write(buf);
        self.watch.busy_since.store(0, Ordering::Release);
        if matches!(r, Ok(n) if n > 0) {
            self.watch.wrote.store(true, Ordering::Release);
        }
        r
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The calling thread's kernel task id; 0 where there is none to read (the host-side tests on macOS).
fn current_tid() -> i32 {
    #[cfg(target_os = "linux")]
    // SAFETY: gettid takes no arguments and cannot fail.
    return unsafe { libc::syscall(libc::SYS_gettid) } as i32;
    #[cfg(not(target_os = "linux"))]
    return 0;
}

/// The state letter of a `/proc/<pid>/task/<tid>/stat` line (`R`, `S`, `D`, ...): the field after the
/// command name, which sits in parentheses and may hold spaces or parentheses itself.
fn task_state(stat: &str) -> Option<char> {
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

/// How long the relay's first device write must have been under way before [`SerialCheck`] looks.
const SERIAL_BUSY_MS: u64 = 2_000;
/// Samples in a row, at least [`SERIAL_SAMPLE_MS`] apart, of the writer asleep uninterruptibly.
const SERIAL_D_SAMPLES: u32 = 4;
const SERIAL_SAMPLE_MS: u64 = 250;

/// Whether the evidence says the driver serializes reads and writes ([`AccIo::Direct`]): no device write
/// has completed in this process, the first has been under way [`SERIAL_BUSY_MS`] with the writer asleep
/// uninterruptibly ('D', a plain `mutex_lock`) on [`SERIAL_D_SAMPLES`] samples in a row, and the host
/// sent twice or more meanwhile, so a host is there and reading. On the dev adapter's driver a writer
/// waits for the host interruptibly ('S'), and a host that is sending HELLOs takes the HELLO_ACK at
/// once, so its first write never stalls this way.
fn serial_driver(
    wrote: bool,
    busy_for_ms: u64,
    d_samples: u32,
    reads_meanwhile: u64,
) -> bool {
    !wrote && busy_for_ms >= SERIAL_BUSY_MS && d_samples >= SERIAL_D_SAMPLES && reads_meanwhile >= 2
}

/// Looks for a driver that serializes reads and writes, from the poll loop, while the relay runs.
struct SerialCheck {
    watch: std::sync::Arc<WriterWatch>,
    d_samples: u32,
    last_sample: u64,
}

impl SerialCheck {
    fn new(watch: std::sync::Arc<WriterWatch>) -> Self {
        Self { watch, d_samples: 0, last_sample: 0 }
    }

    /// Called each pass of the loop; reads the writer's state at most every [`SERIAL_SAMPLE_MS`], and only
    /// while its first write is stuck. True once [`serial_driver`] says so.
    fn tick(
        &mut self,
        now: u64,
    ) -> bool {
        let w = &self.watch;
        if w.wrote.load(Ordering::Acquire) {
            return false;
        }
        let since = w.busy_since.load(Ordering::Acquire);
        if since == 0 || now.saturating_sub(since) < SERIAL_BUSY_MS {
            self.d_samples = 0;
            return false;
        }
        if now.saturating_sub(self.last_sample) < SERIAL_SAMPLE_MS {
            return false;
        }
        self.last_sample = now;
        let tid = w.tid.load(Ordering::Acquire);
        let state = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat"))
            .ok()
            .and_then(|s| task_state(&s));
        self.d_samples = if state == Some('D') { self.d_samples + 1 } else { 0 };
        let reads = w.reads.load(Ordering::Acquire).saturating_sub(w.reads_at_busy.load(Ordering::Acquire));
        serial_driver(false, now.saturating_sub(since), self.d_samples, reads)
    }
}

/// Record that this unit's driver serializes reads and writes ([`ACC_DIRECT_FLAG`]), with the evidence.
fn flag_direct_io(why: &str) {
    let saved = std::path::Path::new(ACC_DIRECT_FLAG)
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| {
            let tmp = format!("{ACC_DIRECT_FLAG}.tmp");
            std::fs::write(&tmp, format!("{why}\n"))?;
            std::fs::rename(&tmp, ACC_DIRECT_FLAG)
        });
    if let Err(e) = saved {
        eprintln!("[ocbmd] could not keep {ACC_DIRECT_FLAG} ({e}); {ACC_DIRECT_TMP_FLAG} holds it until power-off");
        let _ = std::fs::write(ACC_DIRECT_TMP_FLAG, format!("{why}\n"));
    }
}

/// Each relay thread's stack: a copy loop over a heap buffer needs little.
const RELAY_STACK: usize = 128 * 1024;

/// Copy `from` to `to`, in order, until `from` ends or either side fails; says why it stopped. A relay
/// thread's whole body, apart so a test can run it on pipes.
fn relay(
    mut from: impl Read,
    mut to: impl Write,
    buf_len: usize,
) -> String {
    let mut buf = vec![0u8; buf_len];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => return "end of stream".to_string(),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return format!("read failed: {e}"),
        };
        // write_all retries EINTR itself.
        if let Err(e) = to.write_all(&buf[..n]) {
            return format!("write failed: {e}");
        }
    }
}

/// A pipe as (read end, write end), close-on-exec so the console's shell never holds an end open.
fn cloexec_pipe() -> std::io::Result<(File, File)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors pipe(2) writes.
    #[cfg(target_os = "linux")]
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    // No pipe2 on macOS, where the host-side tests build: set the flag after.
    #[cfg(not(target_os = "linux"))]
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe(2) just created both descriptors, and nothing else owns them.
    let ends = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    for f in [&ends.0, &ends.1] {
        // SAFETY: F_SETFD on a descriptor `ends` owns.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(ends)
}

fn set_nonblocking(f: &File) {
    // SAFETY: F_GETFL/F_SETFL on a descriptor this File owns.
    unsafe {
        let fl = libc::fcntl(f.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(f.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // `ocbmd jffs2-extract MTD2 OUT`: a tool run, not the daemon (ocbm_restore.sh's decoder; see jffs2.rs).
    if let Some(code) = jffs2::cli(&args) {
        std::process::exit(code);
    }
    // `ocbmd wpa [-p DIR] IFACE COMMAND...`: one request to the station's supplicant, for the keeper and the bench
    // (wpa.rs). Also a tool run, before the lock.
    if let Some(code) = wpa::cli(&args) {
        std::process::exit(code);
    }
    // `ocbmd edmac IFACE`: the radio firmware's 2.4 GHz energy detect off through IFACE, once per driver load, for the
    // radio scripts with a Wi-Fi link set up (edmac.rs, ADDENDUM 29). Also a tool run, before the lock.
    if let Some(code) = edmac::cli(&args) {
        std::process::exit(code);
    }
    // Singleton guard BEFORE anything with a side effect — see [`PID_LOCK_FILE`]. The fd is held
    // (never closed) for the process lifetime; the kernel releases the lock when we exit.
    let _pid_lock = match acquire_pid_lock(PID_LOCK_FILE) {
        Ok(fd) => fd,
        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            eprintln!("[ocbmd] another instance holds {PID_LOCK_FILE} — exiting");
            // 0, NOT 1: inittab/run_ocbmd.sh respawn on exit, and a duplicate that keeps exiting
            // non-zero is a restart storm against a perfectly healthy first instance.
            std::process::exit(0);
        }
        // A /tmp we cannot even create a file in is not a reason to leave the box without its
        // daemon — come up unguarded, but say so.
        Err(e) => {
            eprintln!("[ocbmd] pid lock {PID_LOCK_FILE} unusable ({e}) — continuing unguarded");
            -1
        }
    };
    // panic = "abort" workspace-wide, so a panic is the last thing this process ever does and the
    // hook's output is the only record of it. Chain rather than replace: the default hook carries
    // the location and any RUST_BACKTRACE.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("[ocbmd] PANIC: {info}");
        prev_hook(info);
    }));
    eprintln!(
        "[ocbmd] start pid={} version={}",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    );
    // The Bluetooth probe thread. Started here — after the singleton guard, so a losing duplicate
    // never touches the controller — and never joined; see [`BtProbe`]. The other two extra threads
    // are the accessory relay's, below ([`start_acc_relay`]).
    let bt = bt_probe_start();
    let acc = OpenOptions::new()
        .read(true)
        .write(true)
        .open(ACC_DEV)
        .unwrap_or_else(|e| {
            eprintln!("open {}: {}", ACC_DEV, e);
            std::process::exit(1);
        });
    // The accessory is read and written by two relay threads through pipes, where this unit's driver
    // allows it; this loop then only ever touches the pipes, which poll and refuse to block as asked.
    // O_NONBLOCK on the device itself never worked: see [`start_acc_relay`]. A driver that serializes
    // reads and writes gets the loop itself instead ([`AccIo`]).
    let flagged = std::path::Path::new(ACC_DIRECT_FLAG).exists() || std::path::Path::new(ACC_DIRECT_TMP_FLAG).exists();
    let acc_io = AccIo::choose(std::env::var("OCBMD_ACC_IO").ok().as_deref(), flagged);
    eprintln!(
        "[ocbmd] accessory I/O: {}",
        match acc_io {
            AccIo::Relay => "relay threads",
            AccIo::Direct => "single-threaded (this unit's driver serializes reads and writes)",
        }
    );
    // The Wi-Fi link (wifi.rs): with a link key on flash this start takes Wi-Fi hosts too, in its mode (the hotspot, or
    // mode ap). Without one, or for the one USB-only start after a USB host took the box on a serializing driver, this
    // is the USB daemon of 2.7.1.
    let usb_once = wifi::take_usb_once();
    // The start a USB-only start went back to Wi-Fi hosts with after its USB host's CT_STOP: no session without a host.
    let after_stop = wifi::take_back_after_stop();
    let link_conf = wifi::read_link_conf(wifi::LINK_FILE);
    let wifi_mode = link_conf.is_some() && !usb_once;
    if usb_once && link_conf.is_some() {
        eprintln!(
            "[ocbmd] wifi: this start is USB only (a USB host took the box on a driver that serializes reads and \
             writes); Wi-Fi hosts again once its USB host has left (CT_STOP) and USB is quiet {} s",
            wifi::HOLD_SILENCE.as_secs()
        );
    }
    let (heard, answered) = host_frames_on_record();
    // M3: offered only on an adapter with no link, never used (setup.rs), whose boot no host has spoken in yet.
    let setup_on = !wifi_mode && link_conf.is_none() && !usb_once && !heard && setup::wanted();
    // On a serializing driver the Wi-Fi side, and a start that may offer the set-up network, read USB on a thread of
    // their own and never write it: the loop's own read of the device sleeps in acc_read while no USB host speaks, and
    // Wi-Fi hosts or set-up clients with it (the review of 24 Nov, G). A USB host's HELLO, or its frames that keep
    // coming, restart ocbmd for one plain USB start (Daemon::usb_host_on_reader_only).
    let usb_reader_only = acc_io == AccIo::Direct && (wifi_mode || setup_on);
    let (AccRelay { from_host, to_host }, writer_watch, usb_reader) = if usb_reader_only {
        start_acc_reader(acc, || OpenOptions::new().read(true).write(true).open(ACC_DEV))
            .map(|(from_host, h)| (AccRelay { from_host, to_host: wifi::sink() }, None, Some(h)))
    } else {
        start_acc_io(acc, acc_io).map(|(a, w)| (a, w, None))
    }
    .unwrap_or_else(|e| {
        eprintln!("[ocbmd] accessory I/O could not start ({e}) — exiting");
        std::process::exit(1);
    });
    let mut serial_check = writer_watch.map(SerialCheck::new);
    // Local A/V seam listeners: the box session forwards video->:9001, media audio->:9002; ocbmd
    // muxes each onto its OCBM channel. Non-blocking so they slot into the poll loop.
    // A failed bind used to be dropped SILENTLY by a `filter_map(...ok())`, which is how a second
    // ocbmd could come up with a perfect control plane and no A/V at all — no log line anywhere said
    // so. Every failure is now reported, and the two seams without which the box projects nothing
    // are fatal. :9003/:9004/:9005 stay optional on purpose: the voice, metadata and cluster lanes
    // are per-deployment (a CarPlay-only or non-cluster box never opens them), and taking down main
    // projection because the cluster port is occupied would be the worse failure.
    let mut av_listeners: Vec<(TcpListener, u16)> = Vec::new();
    let mut missing_required = false;
    for (port, ch, required) in [
        (9001u16, p::CH_VIDEO, true),
        (9002u16, p::CH_MEDIA_AUDIO, true),
        (9003u16, p::CH_ALT_AUDIO, false),
        (9004u16, p::CH_METADATA, false),
        (9005u16, p::CH_ALT_VIDEO, false),
        (9006u16, p::CH_TUNNEL, false),
    ] {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => {
                let _ = l.set_nonblocking(true);
                av_listeners.push((l, ch));
            }
            Err(e) => {
                eprintln!("[ocbmd] bind 127.0.0.1:{port} failed: {e}");
                missing_required |= required;
            }
        }
    }
    if missing_required {
        eprintln!("[ocbmd] required A/V seam listener missing — exiting");
        std::process::exit(1);
    }
    let mut wifi_side = wifi::Side::off();
    wifi_side.conf = link_conf.clone();
    wifi_side.usb_direct = usb_reader_only;
    // A USB-only start: the USB host that took the box is away until its HELLO or SUBSCRIBE (Daemon::back_at), and the
    // alarm is set before the loop's first read of the device, which may wait for that host.
    wifi_side.back = (usb_once && link_conf.is_some()).then(Instant::now);
    if let Some(t) = wifi_side.back {
        wifi_side.wake = Some(t + wifi::HOLD_SILENCE);
        quiet_alarm(wifi::HOLD_SILENCE.as_secs() as u32 + 1);
    }
    if wifi_mode {
        wifi_side.resume_trial(Instant::now()); // a band change on trial from before this start: its whole time again
    }
    let acc_out = if wifi_mode {
        // Nobody holds the box yet: the output goes to the sink until a host takes it (Daemon::admit).
        wifi_side.usb_out = (acc_io == AccIo::Relay).then_some(to_host);
        match wifi_side.start(link_conf.as_ref().expect("wifi_mode needs the link")) {
            Ok(()) => {
                eprintln!("[ocbmd] wifi: link set up: taking USB and Wi-Fi hosts, one at a time");
                wifi::sink()
            }
            Err(e) => match wifi_side.usb_out.take() {
                Some(u) => {
                    eprintln!("[ocbmd] wifi: the listener could not start ({e}); USB hosts only this start");
                    u
                }
                None => {
                    // A serializing driver read on the Wi-Fi side's thread, and no Wi-Fi side: one plain USB start.
                    eprintln!("[ocbmd] wifi: the listener could not start ({e}); restarting for one USB-only start");
                    wifi::set_usb_once();
                    std::process::exit(1);
                }
            },
        }
    } else {
        to_host
    };
    let mut d = Daemon {
        acc: acc_out,
        seq: 0,
        ptm: None,
        file: FileState::default(),
        av_listeners,
        av_conns: Vec::new(),
        out_hi: OutQueue::default(),
        out_console: OutQueue::default(),
        out_video: OutQueue::default(),
        out_alt_video: OutQueue::default(),
        out_tunnel: OutQueue::default(),
        out_audio: OutQueue::default(),
        out_log: OutQueue::default(),
        out_lo: OutQueue::default(),
        log: LogTail::default(),
        wire_owner: None,
        av_dropped: 0,
        av_backpressured: false,
        lo_dropped: 0,
        lo_capped: false,
        lo_resync: false,
        last_phone_check: None,
        subscribed: false,
        last_hb: None,
        present: false,
        hb_unsub_nudged_at: None,
        host_name: None,
        last_frame: None,
        box_health: None,
        bt,
        last_box_health_check: None,
        host_instance: None,
        rearm_deadline: None,
        present_cleared_at: None,
        phone_ident: None,
        phone_ident_written: None,
        last_phone_ident_check: None,
        last_forget_check: None,
        host_replaced: false,
        host_reattached: false,
        rekey_av: false,
        cfg: Vec::new(),
        input_sock: None,
        input_fwd: 0,
        input_dropped: 0,
        mic_sock: None,
        mic_rx: Vec::new(),
        mic_uplink_on: false,
        mic_fwd: 0,
        phone_state: None,
        pairing_code: None,
        bt_phase: None,
        last_pairing_check: None,
        last_bt_phase_check: None,
        proj_mode: None,
        last_proj_mode_check: None,
        last_health_log: None,
        heard,
        answered,
        wifi: wifi_side,
        selfs: None,
        attach_live: false,
        setup: if setup_on { setup::Setup::waiting(Instant::now()) } else { setup::Setup::never() },
        meta_keep: meta::MetaKeep::default(),
        scan: scan::Scan::default(),
    };
    let direct_io = acc_io == AccIo::Direct;
    let mut reasm = p::Reassembler::new();
    let mut rbuf = vec![0u8; p::HDR_LEN + p::MAX_PAYLOAD];
    let mut plbuf = vec![0u8; p::MAX_PAYLOAD];
    // Hoisted out of the Kind::AvConn dispatch arm (perf): it declared a fresh ~64 KiB stack array,
    // whose zero-init on EVERY readable wake wipes the Cortex-A7's whole L1D.
    // Reuse is safe: contents are always overwritten by the read and only buf[..n] is consumed.
    let mut avbuf = vec![0u8; p::MAX_PAYLOAD];
    // Initialize the presence flag to "0" at startup: `present` starts false but set_present is
    // edge-guarded, so without this an ocbmd restart could leave a stale "1" from a prior crash.
    write_flag_atomic(HOST_PRESENT_FLAG, false);
    // Drop any config left by a prior (crashed) session so carplayd never reads a stale one at idle.
    clear_cfg_file();
    // Same for a stale CT_RADIO inhibit from a crashed prior ocbmd (tmpfs, but a daemon respawn
    // without a reboot would otherwise inherit it).
    let _ = std::fs::remove_file(RADIO_OFF_FLAG);
    // And for a set-up network a prior ocbmd left up: no window of this process's is open yet (setup.rs); its set-up
    // code on the adapter's Bluetooth too.
    setup::orphan_down("from an earlier ocbmd");
    setup::code_orphan_off();
    // Create the liveness stamp (see [`ALIVE_FILE`]) — and note File::create also freshens the mtime
    // of one left behind by a predecessor, so a new instance never inherits a stale "wedged" reading.
    if let Err(e) = File::create(ALIVE_FILE) {
        eprintln!("[ocbmd] cannot create {ALIVE_FILE} ({e}) — supervisor liveness unavailable");
    }
    // M2: with the Wi-Fi link set up, the CarPlay session starts now, with no host (Daemon::self_session_start), save
    // after a USB host's CT_STOP (Daemon::self_session_at_start). A parked mark an earlier ocbmd left goes first (a
    // USB-only start, say, has no session of its own).
    wifi::set_parked(false);
    d.self_session_at_start(after_stop, Instant::now());
    let mut last_alive_touch: Option<Instant> = None;
    let mut usb_rearmed = Instant::now();
    // Auto-reap forked children (the CONSOLE root shell) so exited console sessions don't become
    // zombies. Nothing here waitpid()s, so ignoring SIGCHLD is safe and cleaner than tracking pids.
    //
    // BUT: this makes every waitpid() in this process return ECHILD, so anything spawning a child
    // here must not depend on its exit status — no `Command::output()`, no `Command::status()`.
    // `ssp_enabled()` did, and silently answered `false` forever; see its doc comment. The two
    // Command users left (`ssp_enabled`, the `MGMT_REBOOT` spawn) both read a pipe or fire-and-forget.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
    }

    // Hoisted out of the loop (perf): the poll set is rebuilt thousands of times/sec during A/V, and
    // a fresh Vec each pass re-allocates both every wake. clear() keeps the capacity.
    let mut fds: Vec<libc::pollfd> = Vec::new();
    let mut kinds: Vec<Kind> = Vec::new();
    loop {
        // rebuild the pollfd set each pass: the accessory relay's two pipes (+POLLOUT if backlog) and the
        // device itself (hangup only) + PTY + the seams
        let want_out = !d.out_hi.is_empty()
            || !d.out_video.is_empty()
            || !d.out_alt_video.is_empty()
            || !d.out_tunnel.is_empty()
            || !d.out_audio.is_empty()
            || !d.out_console.is_empty()   // audit B3: without this, console-only backlog never arms POLLOUT → the tail freezes when unsubscribed (poll blocks -1)
            || !d.out_log.is_empty()       // same for the log tail, now that the poll can really sleep
            || !d.out_lo.is_empty();
        fds.clear();
        kinds.clear();
        // USB's input; not once its reader has ended while it did not hold the box (Wi-Fi mode carries on without it).
        if !d.wifi.usb_gone {
            fds.push(libc::pollfd {
                fd: from_host.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            kinds.push(Kind::Acc);
        }
        // The Wi-Fi link (wifi.rs): authenticated connections waiting, and each link's input.
        if let Some(l) = d.wifi.listener.as_ref() {
            fds.push(libc::pollfd { fd: l.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            kinds.push(Kind::LinkWake);
        }
        if let Some(l) = d.setup.listener.as_ref() {
            fds.push(libc::pollfd { fd: l.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            kinds.push(Kind::SetupWake);
        }
        for (idx, l) in d.wifi.links.iter().enumerate() {
            fds.push(libc::pollfd { fd: l.from_host.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            kinds.push(Kind::Link(idx));
        }
        // Always in the set, so the writer thread's end (POLLERR) is seen even with nothing to send.
        fds.push(libc::pollfd {
            fd: d.acc.as_raw_fd(),
            events: if want_out { libc::POLLOUT } else { 0 },
            revents: 0,
        });
        kinds.push(Kind::AccOut);
        // The device itself is not polled: the reader thread is inside `acc_read` all the time, and the
        // driver's `_acc_poll` is not something to run beside it. A torn-down gadget fails that read
        // (EIO), the thread ends, and its pipe's EOF ends this daemon for a fresh fd, as the device's
        // own POLLHUP did.
        if let Some(ptm) = d.ptm.as_ref() {
            fds.push(libc::pollfd {
                fd: ptm.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            kinds.push(Kind::Pty);
        }
        if let Some(s) = d.mic_sock.as_ref() {
            // Poll the mic seam read-side only (writes are best-effort in forward_mic) so the
            // `uplink on/off` back-channel reaches the host promptly.
            fds.push(libc::pollfd {
                fd: s.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            kinds.push(Kind::Mic);
        }
        for (idx, (l, _)) in d.av_listeners.iter().enumerate() {
            fds.push(libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            kinds.push(Kind::AvListen(idx));
        }
        for (idx, (s, ch, _fresh)) in d.av_conns.iter().enumerate() {
            // Backpressure each VIDEO seam on ITS OWN queue only (audit H1): pull the next chunk once THAT
            // stream has drained, so a slow pipe throttles that iPhone encoder instead of us dropping
            // P-frames (task #33) — and the cluster (:9005) can never gate the main 4K seam (:9001). Audio
            // (low-rate) is never gated so it never starves behind video. Route A's proxy tunnel is gated
            // the same way: its bytes are a TLS stream that must never be dropped, so a slow host has to
            // back the phone off over TCP instead.
            let gated = match *ch {
                p::CH_VIDEO => !d.out_video.is_empty(),
                p::CH_ALT_VIDEO => !d.out_alt_video.is_empty(),
                p::CH_TUNNEL => !d.out_tunnel.is_empty(),
                _ => false,
            };
            if gated {
                continue;
            }
            fds.push(libc::pollfd {
                fd: s.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            kinds.push(Kind::AvConn(idx));
        }
        // Bounded timeout while a host is subscribed so the heartbeat watchdog can fire without I/O,
        // OR while a presence re-arm dip is pending so presence_tick can restore the flag on an
        // otherwise-idle box (without this the poll blocks on -1 and the dip never resolves).
        // Block indefinitely only when truly idle.
        let timeout_ms = if d.subscribed
            || d.rearm_deadline.is_some()
            || d.wifi.on
            || d.wifi.pending.is_some()
            || !d.wifi.links.is_empty()
            || d.setup.active()
            || matches!(d.setup.phase, setup::Phase::Waiting(_))
            || d.wifi.back.is_some()
            || d.scan.busy()
        {
            500
        } else {
            LOG_IDLE_POLL_MS
        };
        let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if r < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue; // EINTR: benign, retry
            }
            eprintln!("[ocbmd] poll error: {err} — backing off");
            std::thread::sleep(Duration::from_millis(100)); // avoid a tight 100% CPU spin on a hard error
            continue;
        }
        // A driver that keeps the relay's writer out for good ([`AccIo::Direct`]): keep that on flash and
        // start again on the loop's own I/O. Nothing has reached the host yet, so there is no session to
        // end; the respawned ocbmd answers the host's next HELLO.
        if serial_check.as_mut().is_some_and(|c| c.tick(mono_ms())) {
            let why = "the accessory writer slept uninterruptibly in its first write while the host kept \
                       sending: this unit's driver serializes reads and writes";
            eprintln!("[ocbmd] {why} — restarting with single-threaded I/O");
            flag_direct_io(why);
            write_flag_atomic(HOST_PRESENT_FLAG, false);
            let _ = std::fs::remove_file(ALIVE_FILE);
            std::process::exit(1);
        }
        let mut av_close: Vec<usize> = Vec::new();
        // Newly-accepted A/V producers are DEFERRED to after the dispatch loop: mutating `av_conns`
        // mid-pass would shift the indices the pre-built `Kind::AvConn(idx)` entries hold, misrouting one
        // stream's bytes onto another's channel during a :9005 reconnect (audit M-a).
        let mut av_new: Vec<(TcpStream, u16)> = Vec::new(); // (stream, channel); pushed as fresh below
        // Wi-Fi links that ended this pass, and links authenticated this pass: applied after it, as `av_new` is.
        let mut links_lost: Vec<usize> = Vec::new();
        let mut links_new: Vec<wifi::Authed> = Vec::new();
        let mut setup_new: Vec<wifi::Authed> = Vec::new();
        let now_pass = Instant::now();
        for i in 0..fds.len() {
            let re = fds[i].revents;
            // A Wi-Fi link's writer thread ended (its host went): its pipe, the loop's output now, reports POLLERR.
            // That is the link's end, not USB's.
            if matches!(kinds[i], Kind::AccOut) && re & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                if let Some(Via::Wifi(id)) = d.wifi.via {
                    if let Some(idx) = d.wifi.link_index(id) {
                        links_lost.push(idx);
                    }
                    continue;
                }
            }
            if re & libc::POLLIN == 0 {
                // POLLIN is clear. If this is a hangup/error (POLLHUP/POLLERR/POLLNVAL), the fd is
                // PERMANENTLY ready — testing only POLLIN skips it every pass, so poll() returns
                // immediately forever = 100% CPU busy-spin that starves the USB accessory reads.
                // (QC #1243 — this actually wedged the box + our only OCBM console after a CH_CONSOLE
                // PTY detached.) Actively drop the dead fd so it leaves the pollset next rebuild.
                if re & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    match kinds[i] {
                        Kind::Pty => d.ptm = None, // console shell exited → drop the master pty
                        Kind::Mic => d.drop_mic_seam("poll HUP/ERR"), // ensure_mic_seam reconnects on the next tick
                        Kind::AvConn(idx) => av_close.push(idx),
                        Kind::AvListen(_) => {} // a listen socket hangup shouldn't occur; nothing to drop
                        Kind::Link(idx) => links_lost.push(idx),
                        Kind::LinkWake | Kind::SetupWake => {}
                        // Wi-Fi mode, and USB does not hold the box: carry on over Wi-Fi without it.
                        Kind::Acc if d.wifi.on && d.wifi.via != Some(Via::Usb) => {
                            eprintln!("[ocbmd] wifi: USB's reader ended while USB did not hold the box; carrying on over Wi-Fi (restart once idle)");
                            d.wifi.usb_gone = true;
                            d.wifi.restart_when_idle = true;
                        }
                        Kind::Acc | Kind::AccOut => {
                            // The USB accessory transport itself is gone: a relay thread ended because
                            // its read or write of the device failed (a torn-down gadget fails both),
                            // and its pipe end closed. It can't be dropped + reopened in place,
                            // and POLLHUP stays ready forever, so continuing would log-flood + 100% CPU
                            // spin. Exit so run_ocbmd.sh (inittab respawn) restarts us with a fresh
                            // accessory fd once USB is back — the daemon's designed recovery path.
                            // (A host-app quit does NOT trigger this: it stops reading bulk but leaves the
                            // gadget bound, and the writer thread just waits.)
                            eprintln!("[ocbmd] accessory POLLHUP/POLLERR — USB transport gone; exiting for respawn");
                            clear_session_state_for_exit(INSTALL_MODE_FILE, start_install_finish);
                            std::process::exit(1);
                        }
                    }
                }
                continue; // POLLOUT-only wake is handled by the drain() below; dead fds handled above
            }
            match kinds[i] {
                Kind::Acc => {
                    // QC 2026-07-25: the POLLHUP busy-spin guard above only fires when POLLIN is
                    // CLEAR. Many drivers assert POLLIN alongside POLLERR/POLLHUP on teardown (to
                    // unblock readers), and in that case dispatch lands here instead — where the old
                    // `unwrap_or(0)` mapped BOTH a persistent EIO and a genuine EOF to "no data": no
                    // progress, no exit, and poll returns instantly forever. That is the exact 100%-CPU
                    // wedge the guard above exists to prevent, on the one fd that matters most.
                    // Treat Ok(0) (EOF) and any non-WouldBlock error as transport death, taking the
                    // same exit-for-respawn path. This reads the reader thread's pipe: EOF there means
                    // the thread's read of the device failed and it ended (see `start_acc_relay`).
                    let res = (&from_host).read(&mut rbuf);
                    let ended = match &res {
                        Ok(0) => true,
                        Ok(_) => false,
                        Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted),
                    };
                    // Wi-Fi mode, and USB does not hold the box: carry on over Wi-Fi without it.
                    if ended && d.wifi.on && d.wifi.via != Some(Via::Usb) {
                        eprintln!("[ocbmd] wifi: USB's reader ended while USB did not hold the box; carrying on over Wi-Fi (restart once idle)");
                        d.wifi.usb_gone = true;
                        d.wifi.restart_when_idle = true;
                        continue;
                    }
                    match res {
                        Ok(0) => {
                            eprintln!(
                                "[ocbmd] accessory EOF on read — USB transport gone; exiting for respawn"
                            );
                            clear_session_state_for_exit(INSTALL_MODE_FILE, start_install_finish);
                            std::process::exit(1);
                        }
                        Ok(n) => {
                            reasm.push(&rbuf[..n]);
                            while let Some((ch, flags, len)) = reasm.next(&mut plbuf) {
                                d.usb_frame(ch, flags, &plbuf[..len], now_pass); // no per-frame copy
                            }
                        }
                        // Spurious wake, or a signal-interrupted read. ocbmd installs no signal
                        // handlers today so EINTR is not expected, but treating it as transport death
                        // would be plainly wrong if that ever changes — retry on the next pass instead.
                        Err(ref e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => {
                            eprintln!(
                                "[ocbmd] accessory read error ({e}) — USB transport gone; exiting for respawn"
                            );
                            clear_session_state_for_exit(INSTALL_MODE_FILE, start_install_finish);
                            std::process::exit(1);
                        }
                    }
                }
                Kind::Pty => {
                    let mut t = [0u8; 4096];
                    // WouldBlock-aware (audit #5): the master is now O_NONBLOCK, so a spurious POLLIN wake
                    // can return WouldBlock — it must NOT be mistaken for EOF (the old `unwrap_or(0)` +
                    // `n==0 => drop` would have killed the console). Only a real Ok(0)/error drops it.
                    // Today the pollset guarantees `ptm` is Some when a Kind::Pty slot exists, but under
                    // panic=abort an unwrap here turns any future reorder into a whole-daemon kill — so a
                    // stale wake is skipped instead.
                    let Some(ptm) = d.ptm.as_mut() else { continue };
                    // Read into a temporary first: the borrow of d.ptm ends here, before the arms
                    // reassign d.ptm / call d.send.
                    let res = ptm.read(&mut t);
                    match res {
                        Ok(0) => d.ptm = None, // true EOF: console shell exited
                        Ok(n) => d.send(p::CH_CONSOLE, p::F_SOM | p::F_EOM, &t[..n]),
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {} // no data yet
                        Err(_) => d.ptm = None,
                    }
                }
                Kind::Mic => {
                    // the mic seam's `uplink on/off` back-channel → CH_CTRL CT_UPLINK to the host
                    d.drain_mic_backchannel();
                }
                Kind::AvListen(idx) => {
                    // accept a local A/V producer (the box session) → tag it with the target channel.
                    // DEFER the av_conns mutation to after the loop (av_new) so it can't shift the indices
                    // this pass's AvConn(idx) entries were built with (audit M-a).
                    let ch = d.av_listeners[idx].1;
                    let accepted = d.av_listeners[idx].0.accept();
                    if let Ok((s, _)) = accepted {
                        let _ = s.set_nonblocking(true);
                        av_new.push((s, ch));
                    }
                }
                Kind::AvConn(idx) => {
                    // stream the A/V bytes onto the target OCBM channel (bulk queue). Read a full
                    // MAX_PAYLOAD chunk (was 32 KB): at 4K@60 this halves the OCBM-frame + USB-write count
                    // per video frame, cutting per-frame syscall/framing overhead on the CPU-bound box.
                    // `avbuf` is hoisted above the loop — see its comment (L1D wipe per wake).
                    let ch = d.av_conns[idx].1;
                    let res = d.av_conns[idx].0.read(&mut avbuf);
                    match res {
                        Ok(0) => av_close.push(idx),
                        Ok(n) => {
                            // FIRST frame from this producer carries F_NEW_SOURCE: the previous producer
                            // on this channel was dropped without draining, so the host must discard the
                            // partial message it is still holding rather than splice this one onto it.
                            // Advisory + connection-scoped — no byte of the seam payload is inspected.
                            let mut fl = p::F_SOM | p::F_EOM;
                            if d.av_conns[idx].2 {
                                fl |= p::F_NEW_SOURCE;
                                d.av_conns[idx].2 = false;
                            }
                            if ch == p::CH_METADATA {
                                d.metadata_chunk(fl, &avbuf[..n]);
                            } else {
                                d.send(ch, fl, &avbuf[..n]);
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => av_close.push(idx),
                    }
                }
                // Never asked for POLLIN: the output pipe is polled for room only.
                Kind::AccOut => {}
                // Authenticated Wi-Fi connections: links once this pass is over (indices stay put meanwhile).
                Kind::LinkWake => {
                    if let Some(l) = d.wifi.listener.as_mut() {
                        l.drain_wake();
                        while let Ok(a) = l.rx.try_recv() {
                            links_new.push(a);
                        }
                    }
                }
                // A completed set-up exchange (M3): a set-up link once this pass is over.
                Kind::SetupWake => {
                    if let Some(l) = d.setup.listener.as_mut() {
                        l.drain_wake();
                        while let Ok(a) = l.rx.try_recv() {
                            setup_new.push(a);
                        }
                    }
                }
                // A Wi-Fi link's input: its frames through the one-host gate (Daemon::admit), as USB's are.
                Kind::Link(idx) => {
                    let Some(link) = d.wifi.links.get_mut(idx) else { continue };
                    let frames: Vec<(u16, u8, Vec<u8>)> = match (&link.from_host).read(&mut rbuf) {
                        Ok(0) => {
                            links_lost.push(idx);
                            continue;
                        }
                        Ok(n) => {
                            link.reasm.push(&rbuf[..n]);
                            let mut v = Vec::new();
                            while let Some((ch, flags, len)) = link.reasm.next(&mut plbuf) {
                                v.push((ch, flags, plbuf[..len].to_vec()));
                            }
                            v
                        }
                        Err(ref e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => continue,
                        Err(_) => {
                            links_lost.push(idx);
                            continue;
                        }
                    };
                    for (ch, flags, pl) in frames {
                        if !d.link_frame(idx, ch, flags, &pl, now_pass) {
                            d.wifi.links[idx].close();
                            links_lost.push(idx);
                            break;
                        }
                    }
                }
            }
        }
        // The Wi-Fi links that ended (reverse index order keeps the rest valid), then the new ones, at most
        // MAX_CANDIDATES waiting for their HELLO: the oldest waiting goes first.
        links_lost.sort_unstable();
        links_lost.dedup();
        for &idx in links_lost.iter().rev() {
            if idx < d.wifi.links.len() {
                d.link_lost(idx);
            }
        }
        for a in links_new {
            d.wifi_band_heard(); // a completed handshake: a band on trial is kept if the AP runs it
            let (id, peer) = (a.id, wifi::peer_short(&a.peer));
            match wifi::start_link(a) {
                Ok(l) => {
                    while d.wifi.links.iter().filter(|l| !l.admitted).count() >= wifi::MAX_CANDIDATES {
                        let Some(old) = d.wifi.links.iter().position(|l| !l.admitted) else { break };
                        eprintln!("[ocbmd] wifi: link {} closed: too many links waiting for their HELLO", d.wifi.links[old].id);
                        d.wifi.links.remove(old);
                    }
                    eprintln!("[ocbmd] wifi: link {id} from {peer} authenticated; waiting for its HELLO");
                    d.wifi.links.push(l);
                }
                Err(e) => eprintln!("[ocbmd] wifi: link {id} from {peer} could not start ({e})"),
            }
        }
        for a in setup_new {
            d.setup_link(a);
        }
        if d.setup.active() || matches!(d.setup.phase, setup::Phase::Waiting(_)) {
            d.setup_tick(Instant::now());
        }
        if d.wifi.on
            || d.wifi.pending.is_some()
            || !d.wifi.links.is_empty()
            || d.wifi.restart_when_idle
            || d.wifi.back.is_some()
            || d.wifi.wake.is_some()
        {
            d.wifi_tick(Instant::now(), direct_io);
        }
        // The reader-only start's USB read, issued afresh every USB_REARM (start_acc_reader): USB's only ear there.
        if let Some(h) = usb_reader.as_ref() {
            if now_pass.duration_since(usb_rearmed) >= USB_REARM {
                usb_rearmed = now_pass;
                usb_rearm(h);
            }
        }
        // drop closed A/V connections (reverse index order keeps the rest valid)
        av_close.sort_unstable();
        av_close.dedup();
        for &idx in av_close.iter().rev() {
            if idx < d.av_conns.len() {
                // The metadata seam's producer gone (its carplayd's session over): what it said goes with it.
                if d.av_conns[idx].1 == p::CH_METADATA {
                    d.meta_keep.clear();
                }
                d.av_conns.remove(idx);
            }
        }
        // A same-host reattach asked for fresh keys (`rekey_av`): close the live producers now that the
        // pass's indices are spent, and before this wake's accepts, which are fresh producers already.
        if std::mem::take(&mut d.rekey_av) {
            d.rekey_av_seams();
        }
        // Now apply the deferred accepts (indices are no longer needed). One producer per channel: drop
        // any stale prior connection on the same channel (a re-SETUP reconnects) so av_conns can't grow
        // with orphaned local sockets.
        // `true` = fresh: its first forwarded frame gets F_NEW_SOURCE (see the `av_conns` field comment).
        for (s, ch) in av_new {
            // A new metadata producer is a new session's (or a new stream): nothing kept from the last is replayed.
            if ch == p::CH_METADATA {
                d.meta_keep.clear();
            }
            d.av_conns.retain(|(_, c, _)| *c != ch);
            d.av_conns.push((s, ch, true));
        }
        // Watchdog AFTER the dispatch loop: any heartbeat that arrived in this wake has now refreshed
        // `last_hb`, so we never spuriously tear down a live session on a beat that already landed.
        d.presence_tick(Instant::now());
        // Keep the mic back-channel to carplayd connected while a session is live, so the `uplink on`
        // gate can reach the host the instant iOS opens a type-100 `input` SETUP (before any mic PCM
        // exists). Cheap refused-connect while carplayd is down; the ≤500 ms subscribed poll cadence
        // throttles the retry. See ensure_mic_seam for the deadlock this avoids.
        if d.subscribed {
            d.ensure_mic_seam();
        }
        d.drain(); // non-blocking flush (hi priority first)

        // Liveness LAST, so the stamp means "a whole dispatch pass completed", not "poll() returned".
        // The `continue` paths above (EINTR, hard poll error) deliberately skip it: a loop that only
        // ever fails poll() is exactly the wedge the supervisor should escalate on.
        let now = Instant::now();
        if last_alive_touch.is_none_or(|t| now.duration_since(t) >= ALIVE_TOUCH_INTERVAL) {
            last_alive_touch = Some(now);
            touch_alive_file();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn policy_request_wraps_the_host_body_for_btd() {
        assert_eq!(
            policy_request(r#"{"autoConnect":true,"order":["AA:BB:CC:DD:EE:01"]}"#).as_deref(),
            Some("{\"cmd\":\"policy\",\"autoConnect\":true,\"order\":[\"AA:BB:CC:DD:EE:01\"]}\n")
        );
        assert_eq!(policy_request("{}").as_deref(), Some("{\"cmd\":\"policy\"}\n"));
    }

    #[test]
    fn policy_request_refuses_anything_but_one_object_on_one_line() {
        assert!(policy_request("").is_none());
        assert!(policy_request("[1,2]").is_none());
        assert!(policy_request("{\"autoConnect\":true}\n{\"cmd\":\"forget\"}").is_none());
        assert!(policy_request(&format!("{{\"order\":\"{}\"}}", "x".repeat(POLICY_BODY_MAX))).is_none());
    }

    #[test]
    fn connect_request_accepts_only_a_mac_or_nothing() {
        assert_eq!(connect_request("").as_deref(), Some("{\"cmd\":\"connect\"}\n"));
        assert_eq!(
            connect_request(" aa:BB:cc:DD:ee:01 ").as_deref(),
            Some("{\"cmd\":\"connect\",\"address\":\"aa:BB:cc:DD:ee:01\"}\n")
        );
        assert!(connect_request("AA:BB:CC:DD:EE").is_none());
        assert!(connect_request("AA:BB:CC:DD:EE:0G").is_none());
        assert!(connect_request("\",\"cmd\":\"forget").is_none());
    }

    #[test]
    fn the_phone_identity_goes_again_when_its_file_is_rewritten() {
        // 2026-11-01 bench: a fresh Carlink was replayed the last session's phone; when that same phone
        // then connected, the unchanged text sent nothing and the app never learned it was live.
        let t0 = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
        let t1 = t0 + Duration::from_secs(17);
        let id = r#"{"name":"iPhone","deviceID":"02:00:00:00:00:0A"}"#;
        assert!(phone_ident_due(id, Some(t0), None, None), "a fresh host is told");
        assert!(!phone_ident_due(id, Some(t0), Some(id), Some(t0)), "nothing new");
        assert!(phone_ident_due(id, Some(t1), Some(id), Some(t0)), "the same phone, a new session");
        assert!(phone_ident_due("{}", Some(t0), Some(id), Some(t0)), "another phone");
        assert!(!phone_ident_due("", None, Some(""), Some(t0)), "no file, still none");
    }

    #[test]
    fn forgetting_the_idle_phone_leaves_the_live_one_alone() {
        // 2026-11-01 bench: Forget on the idle phone restarted btd and ended the live phone's session.
        let live = |mac: &str| Some((true, mac.to_string()));
        assert_eq!(forget_way(live("02:00:00:00:00:0A"), "AA:BB:CC:00:6A:DE"), ForgetWay::KeepLive);
        assert_eq!(forget_way(live("02:00:00:00:00:0A"), "02:00:00:00:00:0a"), ForgetWay::Now, "the live phone itself");
        assert_eq!(forget_way(live(""), "AA:BB:CC:00:6A:DE"), ForgetWay::Now, "a session btd can't name");
        assert_eq!(forget_way(Some((false, String::new())), "AA:BB:CC:00:6A:DE"), ForgetWay::Now);
        assert_eq!(forget_way(None, "AA:BB:CC:00:6A:DE"), ForgetWay::Now, "btd not answering");
        assert_eq!(
            forget_request(" AA:BB:CC:00:6A:DE ").as_deref(),
            Some("{\"cmd\":\"forget\",\"address\":\"AA:BB:CC:00:6A:DE\"}\n")
        );
        assert!(forget_request("\",\"cmd\":\"policy").is_none());
    }

    #[test]
    fn switch_request_needs_a_mac() {
        assert_eq!(
            switch_request(" aa:BB:cc:DD:ee:01 ").as_deref(),
            Some("{\"cmd\":\"switch\",\"address\":\"aa:BB:cc:DD:ee:01\"}\n")
        );
        assert!(switch_request("").is_none(), "a switch must name the phone");
        assert!(switch_request("AA:BB:CC:DD:EE").is_none());
        assert!(switch_request("\",\"cmd\":\"forget").is_none());
    }

    // -----------------------------------------------------------------------------------------
    // Harness for the SESSION/CTRL/MFI paths.
    //
    // `Daemon::send` frames into in-memory `OutQueue`s, never straight to the fd, so a Daemon over
    // /dev/null is a complete and honest test target for everything below: what the box would have
    // put on the wire is exactly what lands in `out_hi`.
    // -----------------------------------------------------------------------------------------

    /// Serializes the tests that move host presence.
    ///
    /// `HOST_PRESENT_FLAG` is ONE path for the whole process (the selftest variant of the real
    /// `/tmp/host_present`), and `cargo test` runs tests in parallel — so a test asserting the flag
    /// reads `0` races every other test whose `CT_SUBSCRIBE` writes `1`. Hold this for the duration
    /// of any test that writes or reads presence. Poisoning is ignored on purpose: the mutex guards
    /// a filesystem path, not invariants, and a panic in one test must not cascade into the rest.
    fn presence_flag_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Serializes the tests that write `HEARD_FILE` and `ANSWERED_FILE`, one path each for the whole
    /// process as with [`presence_flag_lock`].
    fn host_frame_files_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A Daemon with no MFi chip, no listeners and a /dev/null accessory fd.
    fn td() -> Daemon {
        Daemon {
            acc: OpenOptions::new().write(true).open("/dev/null").unwrap(),
            seq: 0,
            ptm: None,
            file: FileState::default(),
            av_listeners: Vec::new(),
            av_conns: Vec::new(),
            out_hi: OutQueue::default(),
            out_console: OutQueue::default(),
            out_video: OutQueue::default(),
            out_alt_video: OutQueue::default(),
            out_tunnel: OutQueue::default(),
            out_audio: OutQueue::default(),
            out_log: OutQueue::default(),
            out_lo: OutQueue::default(),
            log: LogTail::default(),
            wire_owner: None,
            av_dropped: 0,
            av_backpressured: false,
            lo_dropped: 0,
            lo_capped: false,
            lo_resync: false,
            last_phone_check: None,
            subscribed: false,
            last_hb: None,
            present: false,
            hb_unsub_nudged_at: None,
            host_name: None,
        last_frame: None,
            box_health: None,
            // No thread: the tests drive the atomics directly. Seeded with a FRESH all-false sample
            // so the default fixture exercises the normal (probe-healthy) path; the staleness path
            // is reached by resetting `stamp_ms` to 0 (see `health_line_flags_a_stale_bt_probe`).
            bt: {
                let p = std::sync::Arc::new(BtProbe::new());
                p.publish(false, false, false);
                p
            },
            last_box_health_check: None,
            host_instance: None,
            rearm_deadline: None,
            present_cleared_at: None,
            phone_ident: None,
            phone_ident_written: None,
            last_phone_ident_check: None,
            last_forget_check: None,
            host_replaced: false,
            host_reattached: false,
            rekey_av: false,
            cfg: Vec::new(),
            input_sock: None,
            input_fwd: 0,
            input_dropped: 0,
            mic_sock: None,
            mic_rx: Vec::new(),
        mic_uplink_on: false,
            mic_fwd: 0,
            phone_state: None,
            pairing_code: None,
            bt_phase: None,
            last_pairing_check: None,
            last_bt_phase_check: None,
            proj_mode: None,
            last_proj_mode_check: None,
            last_health_log: None,
            // Already heard and answered, so the tests that send a HELLO leave HEARD_FILE and
            // ANSWERED_FILE to the two tests about them (host_frame_files_lock).
            heard: true,
            answered: true,
            wifi: wifi::Side::off(),
            selfs: None,
            attach_live: false,
            setup: setup::Setup::never(),
            meta_keep: meta::MetaKeep::default(),
            scan: scan::Scan::default(),
        }
    }

    /// Pop everything queued on the priority (CTRL) queue as `(channel, flags, payload)`,
    /// parsed back through a real `Reassembler` so the header the host would actually see is the
    /// thing under test.
    fn sent(d: &mut Daemon) -> Vec<(u16, u8, Vec<u8>)> {
        frames(&mut d.out_hi)
    }

    /// The frames queued on out_lo, which carries CH_MGMT among the bulk channels.
    fn sent_lo(d: &mut Daemon) -> Vec<(u16, u8, Vec<u8>)> {
        frames(&mut d.out_lo)
    }

    fn frames(q: &mut OutQueue) -> Vec<(u16, u8, Vec<u8>)> {
        let mut r = p::Reassembler::new();
        r.push(&q.buf[q.cursor..]);
        q.clear();
        let mut out = vec![0u8; p::MAX_PAYLOAD];
        let mut v = Vec::new();
        while let Some((ch, fl, n)) = r.next(&mut out) {
            v.push((ch, fl, out[..n].to_vec()));
        }
        v
    }

    // ---- the one-file install's mode (ccpa/installer/) ----------------------------------------

    fn install_tmp(name: &str) -> String {
        format!("{}/ocbmd_test_install_{}_{name}", std::env::temp_dir().display(), std::process::id())
    }

    #[test]
    fn install_mode_reads_the_three_words_and_nothing_else() {
        let f = install_tmp("mode");
        for (body, want) in [("trial\n", "trial"), ("confirmed", "confirmed"), ("final\n", "final"), ("sideways\n", "none"), ("", "none")] {
            std::fs::write(&f, body).unwrap();
            assert_eq!(install_mode(&f), want, "{body:?}");
        }
        let _ = std::fs::remove_file(&f);
        assert_eq!(install_mode(&f), "none", "no mode file: no one-file install");
    }

    #[test]
    fn confirm_moves_trial_to_confirmed_once_and_refuses_without_an_install() {
        let f = install_tmp("confirm");
        std::fs::write(&f, "trial\n").unwrap();
        assert_eq!(confirm_install(&f), Ok(true));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "confirmed\n");
        assert_eq!(confirm_install(&f), Ok(false), "a second confirm changes nothing");
        std::fs::write(&f, "final\n").unwrap();
        assert_eq!(confirm_install(&f), Ok(false));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "final\n", "final is never moved back");
        let _ = std::fs::remove_file(&f);
        assert!(confirm_install(&f).is_err());
        assert!(!std::path::Path::new(&f).exists(), "a refused confirm creates no mode file");
    }

    #[test]
    fn a_gone_host_starts_the_finish_only_for_a_confirmed_trial() {
        let f = install_tmp("gone");
        for (body, want) in [("confirmed\n", true), ("trial\n", false), ("final\n", false)] {
            std::fs::write(&f, body).unwrap();
            let mut started = false;
            finish_if_confirmed(&f, || started = true);
            assert_eq!(started, want, "{body:?}");
        }
        let _ = std::fs::remove_file(&f);
        let mut started = false;
        finish_if_confirmed(&f, || started = true);
        assert!(!started, "no one-file install: nothing to finish");
    }

    #[test]
    fn a_transport_loss_exit_starts_the_finish_once_presence_reads_gone() {
        // The exits for respawn leave without go_idle, so a confirmed adapter whose USB link dropped kept
        // stock until its next start (the dev adapter, 31 Oct). The finish's grace ends at once on a 1.
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        let f = install_tmp("exit");
        std::fs::write(&f, "confirmed\n").unwrap();
        write_flag_atomic(HOST_PRESENT_FLAG, true);
        let mut flag_at_start = None;
        clear_session_state_for_exit(&f, || flag_at_start = std::fs::read_to_string(HOST_PRESENT_FLAG).ok());
        assert_eq!(flag_at_start.as_deref(), Some("0"), "the finish starts, and only once presence reads 0");
        std::fs::write(&f, "trial\n").unwrap();
        let mut started = false;
        clear_session_state_for_exit(&f, || started = true);
        assert!(!started, "a trial nobody confirmed is not finished");
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn the_adapter_name_is_btds_from_the_first_request() {
        // The app reads MGMT_INFO at SUBSCRIBE, before wlan0 exists: the live address alone gave the serial's
        // suffix (CarLink-0264) while btd named Bluetooth from wlan0 (CarLink-fd6c, the dev adapter, 31 Oct).
        let saved = "wlan0=02:00:00:00:fd:6c\nhci0=02:00:00:00:0c:64\n";
        let serial = "2000.01.01.00000264";
        assert_eq!(bt_name_from(&name_wifi_mac("", saved), serial), "CarLink-fd6c", "radios down: the installer's record");
        assert_eq!(bt_name_from(&name_wifi_mac("02:00:00:00:aa:bb", saved), serial), "CarLink-aabb", "radios up: wlan0 itself");
        assert_eq!(
            bt_name_from(&name_wifi_mac("", "wlan0=\nhci0=02:00:00:00:0c:64\n"), serial),
            "CarLink-0264",
            "no Wi-Fi address saved: the serial, as btd falls back"
        );
        assert_eq!(bt_name_from(&name_wifi_mac("", ""), serial), "CarLink-0264", "no record: a box converted the older way keeps its name");
        // And MGMT_INFO uses it (on a host with no wlan0, as before the radios are up).
        std::fs::write(INSTALL_ADDRESSES, saved).unwrap();
        let info = td().box_info_json();
        let _ = std::fs::remove_file(INSTALL_ADDRESSES);
        assert!(info.contains("\"name\":\"CarLink-fd6c\""), "{info}");
    }

    #[test]
    fn update_hash_takes_64_hex_digits_only() {
        let h = "AB".repeat(32);
        assert_eq!(update_hash(h.as_bytes()), Some("ab".repeat(32)));
        assert_eq!(update_hash(format!("{h}\n").as_bytes()), Some("ab".repeat(32)), "a trailing newline is fine");
        assert!(update_hash(&h.as_bytes()[..63]).is_none());
        assert!(update_hash("zz".repeat(32).as_bytes()).is_none());
        assert!(update_hash(b"").is_none());
    }

    #[test]
    fn update_state_follows_the_journal_then_the_last_outcome() {
        let j = install_tmp("update_journal");
        let r = install_tmp("update_result");
        let _ = std::fs::remove_file(&j);
        let _ = std::fs::remove_file(&r);
        assert_eq!(update_state(&j, &r), "none");
        std::fs::write(&r, "refused 1.1.0 ocbm x: Not enough flash\n").unwrap();
        assert_eq!(update_state(&j, &r), "refused");
        std::fs::write(&j, "journal=1\nfrom=1.0.0 ocbm y\nto=1.1.0 ocbm x\nreplace usr/sbin/ocbmd\n").unwrap();
        assert_eq!(update_state(&j, &r), "installing", "a journal with no \"placed\" is still being swapped in");
        std::fs::write(&j, "journal=1\nreplace usr/sbin/ocbmd\nplaced\n").unwrap();
        assert_eq!(update_state(&j, &r), "trial");
        std::fs::remove_file(&j).unwrap();
        for (line, want) in [
            ("committed 1.1.0 ocbm x (from 1.0.0 ocbm y)", "committed"),
            ("rolled_back 1.1.0 ocbm x: its start-up self-test failed (kept 1.0.0 ocbm y)", "rolled_back"),
            ("trial 1.1.0 ocbm x (from 1.0.0 ocbm y)", "none"),
            ("", "none"),
        ] {
            std::fs::write(&r, line).unwrap();
            assert_eq!(update_state(&j, &r), want, "{line:?}");
        }
        let _ = std::fs::remove_file(&r);
    }

    #[test]
    fn file_sha256_is_busybox_sha256sum_of_the_file() {
        if child_stdout("sha256sum", &["/dev/null"], Duration::from_secs(5)).is_none() {
            return; // a host without sha256sum (macOS before 15): the box always has it
        }
        let f = install_tmp("sha");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            file_sha256(&f).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        std::fs::remove_file(&f).unwrap();
        assert!(file_sha256(&f).is_none(), "a missing package has no hash");
    }

    #[test]
    fn the_preload_state_tells_the_guard_from_the_owner() {
        let p = "/tmp/ocbmd_selftest_preload_state";
        let _ = std::fs::remove_file(p);
        assert_eq!(preload_state(p), "on");
        std::fs::write(p, "guard: 2 unfinished in a row\n").unwrap();
        assert_eq!(preload_state(p), "off_guard");
        std::fs::write(p, "").unwrap();
        assert_eq!(preload_state(p), "off_owner");
        let _ = std::fs::remove_file(p);
    }

    // One test for every verb that goes through the install's and the update's files: cargo runs tests in
    // parallel, and these paths are shared.
    #[test]
    fn mgmt_confirm_update_and_info_go_through_the_install_and_update_files() {
        let _ = std::fs::remove_file(UPDATE_PENDING);
        let _ = std::fs::remove_file(UPDATE_RESULT);
        std::fs::write(INSTALL_MODE_FILE, "trial\n").unwrap();
        let mut d = td();
        assert!(d.box_info_json().contains("\"install\":\"trial\""));
        assert!(d.box_info_json().contains("\"update\":\"none\",\"update_result\":\"\""));

        // Under cfg(test) the update script never exists, so MGMT_UPDATE is refused, nothing runs,
        // and the last outcome stays as it was.
        std::fs::write(UPDATE_RESULT, "committed 1.0.0 ocbm y\n").unwrap();
        let ack = |d: &mut Daemon| sent_lo(d).into_iter().filter(|f| f.0 == p::CH_MGMT).map(|f| f.2).last();
        let _ = sent_lo(&mut d);
        d.handle_mgmt(&[&[p::MGMT_UPDATE][..], "ab".repeat(32).as_bytes()].concat());
        assert_eq!(ack(&mut d), Some(vec![p::MGMT_ACK, p::MGMT_UPDATE, 1]), "no update script");
        d.handle_mgmt(&[p::MGMT_UPDATE, b'x']);
        assert_eq!(ack(&mut d), Some(vec![p::MGMT_ACK, p::MGMT_UPDATE, 1]), "a malformed hash");
        assert!(d.box_info_json().contains("\"update\":\"committed\""));
        std::fs::remove_file(UPDATE_RESULT).unwrap();

        // An update in its trial: no confirm until it settles, and MGMT_INFO says so.
        std::fs::write(UPDATE_PENDING, "journal=1\nreplace usr/sbin/ocbmd\nplaced\n").unwrap();
        d.handle_mgmt(&[p::MGMT_INSTALL_CONFIRM]);
        assert_eq!(install_mode(INSTALL_MODE_FILE), "trial", "no confirm while an update is in its trial");
        assert!(d.box_info_json().contains("\"update\":\"trial\""));
        std::fs::remove_file(UPDATE_PENDING).unwrap();
        std::fs::write(UPDATE_RESULT, "rolled_back 1.1.0 ocbm x: its start-up self-test failed (kept 1.0.0 ocbm y)\n").unwrap();
        let info = d.box_info_json();
        assert!(info.contains("\"update\":\"rolled_back\""));
        assert!(info.contains("\"update_result\":\"rolled_back 1.1.0 ocbm x: its start-up self-test failed (kept 1.0.0 ocbm y)\""));
        std::fs::remove_file(UPDATE_RESULT).unwrap();

        d.handle_mgmt(&[p::MGMT_INSTALL_CONFIRM]);
        assert_eq!(install_mode(INSTALL_MODE_FILE), "confirmed");
        assert!(d.box_info_json().contains("\"install\":\"confirmed\""));
        // Under cfg(test) the revert script never exists, so going back is refused and nothing runs.
        d.handle_mgmt(&[p::MGMT_GO_STOCK]);
        assert_eq!(install_mode(INSTALL_MODE_FILE), "confirmed");
        let _ = std::fs::remove_file(INSTALL_MODE_FILE);
        let _ = std::fs::remove_file(UPDATE_PENDING);
        let _ = std::fs::remove_file(UPDATE_RESULT);
    }

    // ---- mic-uplink gate relay ----------------------------------------------------------------

    /// The one CT_UPLINK the host actually sees, for a given back-channel line.
    fn uplink_payload(line: &str) -> Vec<u8> {
        let mut d = td();
        d.on_mic_backchannel_line(line);
        let out = sent(&mut d);
        assert_eq!(out.len(), 1, "one line must produce exactly one CTRL frame: {out:?}");
        assert_eq!(out[0].0, p::CH_CTRL);
        assert_eq!(out[0].2[0], p::CT_UPLINK);
        out[0].2.clone()
    }

    /// Three tokens in, and the first seven payload bytes must be what they have always been —
    /// every shipped host parses this by fixed offset.
    #[test]
    fn the_uplink_gate_carries_codec_zero_when_the_seam_names_no_codec() {
        let pl = uplink_payload("uplink on 8000 1");
        assert_eq!(pl.len(), 8, "ON grew one byte");
        assert_eq!(pl[1], 1, "state = on");
        assert_eq!(u32::from_le_bytes(pl[2..6].try_into().unwrap()), 8000);
        assert_eq!(pl[6], 1, "mono");
        assert_eq!(pl[7], 0, "no fourth token means PCM, not a guess");
        // carplayd's own line, unchanged.
        assert_eq!(uplink_payload("uplink on 16000 1")[7], 0);
    }

    /// A fourth token never names a codec any more: `msbc` (btd's HFP wideband) is retired, and
    /// the host must keep being told PCM.
    #[test]
    fn a_fourth_uplink_token_is_ignored_and_the_codec_stays_pcm() {
        assert_eq!(uplink_payload("uplink on 16000 1 msbc")[7], 0);
        assert_eq!(uplink_payload("uplink on 16000 1 lc3")[7], 0);
    }

    /// OFF stays the seven-byte all-zero form byte-identically. It is the edge that STOPS a
    /// microphone, and an older host that failed to parse it would keep capturing after the call.
    #[test]
    fn the_uplink_off_edge_is_unchanged() {
        let pl = uplink_payload("uplink off");
        assert_eq!(pl, vec![p::CT_UPLINK, 0, 0, 0, 0, 0, 0]);
        assert_eq!(pl.len(), 7);
    }

    /// Lines that are not ours must not reach the host at all — the seam also carries `touch`/`cmd`.
    #[test]
    fn a_foreign_back_channel_line_sends_nothing() {
        let mut d = td();
        // NB "uplink on…" with no space is NOT in this list: `strip_prefix("uplink on")` has always
        // matched it and this change does not touch that. Nothing produces such a line, and
        // tightening the prefix here would be an unrelated behaviour change.
        for l in ["touch 1 2 3", "cmd whatever", "uplink", "uplink of", "mic 320"] {
            d.on_mic_backchannel_line(l);
        }
        assert!(sent(&mut d).is_empty());
    }

    // ---- CH_LOG universal-log tailer ----------------------------------------------------------

    /// Pop everything queued on the CH_LOG queue, parsed back into entries as the host would see
    /// them: `(source, flags, text)`. The seq/stamp are advisory and would only make these brittle.
    fn log_sent(d: &mut Daemon) -> Vec<(u8, u8, Vec<u8>)> {
        let mut r = p::Reassembler::new();
        r.push(&d.out_log.buf[d.out_log.cursor..]);
        d.out_log.clear();
        let mut out = vec![0u8; p::MAX_PAYLOAD];
        let mut v = Vec::new();
        while let Some((ch, _, n)) = r.next(&mut out) {
            assert_eq!(ch, p::CH_LOG);
            let mut off = 0;
            while off < n {
                let (e, used) = p::decode_log_entry(&out[off..n]).expect("well-formed entry");
                off += used;
                v.push((e.source, e.flags, e.text.to_vec()));
            }
            assert_eq!(off, n, "entries must tile the payload exactly");
        }
        v
    }

    /// Only the LINE entries, as strings — internal notes are separate assertions.
    fn log_lines(v: &[(u8, u8, Vec<u8>)]) -> Vec<String> {
        v.iter()
            .filter(|(s, _, _)| *s != p::LOG_SRC_INTERNAL)
            .map(|(_, _, t)| String::from_utf8_lossy(t).into_owned())
            .collect()
    }

    fn notes(v: &[(u8, u8, Vec<u8>)]) -> Vec<String> {
        v.iter()
            .filter(|(s, f, _)| *s == p::LOG_SRC_INTERNAL && *f & p::LOG_F_DROPPED == 0)
            .map(|(_, _, t)| String::from_utf8_lossy(t).into_owned())
            .collect()
    }

    /// A Daemon whose tailer follows ONE temp file, so a test never touches the real box logs.
    /// The path is leaked because `LogSource` holds a `&'static str` — a handful of bytes per test.
    fn td_log(id: u8, tag: &str) -> (Daemon, String) {
        let path: &'static str = Box::leak(
            format!("/tmp/ocbmd_logtest_{}_{tag}.log", std::process::id()).into_boxed_str(),
        );
        let _ = std::fs::remove_file(path);
        let mut d = td();
        d.log.srcs = vec![LogSource {
            id,
            path,
            fd: None,
            ino: 0,
            off: 0,
            backfill_until: 0,
            partial: Vec::new(),
            partial_clipped: false,
            dropped: 0,
            err_logged: false,
        }];
        d.log.enabled = true;
        (d, path.to_string())
    }

    /// Run one tailer pass NOW, bypassing the Instant gate (a test must not sleep 250 ms).
    fn log_tick_now(d: &mut Daemon) {
        d.log.last_check = None;
        d.log_tick(Instant::now());
    }

    fn append(path: &str, s: &str) {
        let mut f = OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(s.as_bytes()).unwrap();
    }

    #[test]
    fn split_carries_a_partial_line_to_the_next_read() {
        // The property the 8 KB read budget depends on: a line split across two reads must arrive
        // once, whole, and only after its newline — never as two half-lines.
        let (mut partial, mut clipped) = (Vec::new(), false);
        let mut got: Vec<String> = Vec::new();
        let feed = |chunk: &[u8], partial: &mut Vec<u8>, clipped: &mut bool, got: &mut Vec<String>| {
            split_log_lines(chunk, 0, partial, clipped, |line, _t, _end| {
                got.push(String::from_utf8_lossy(line).into_owned())
            });
        };
        feed(b"[a] one\n[b] tw", &mut partial, &mut clipped, &mut got);
        assert_eq!(got, ["[a] one"]);
        assert_eq!(partial, b"[b] tw");
        feed(b"o\n\n[c] three\n", &mut partial, &mut clipped, &mut got);
        assert_eq!(got, ["[a] one", "[b] two", "", "[c] three"]);
        assert!(partial.is_empty(), "a fully consumed chunk leaves no carry");
        // CRLF must not put a control character inside every entry.
        feed(b"[d] crlf\r\n", &mut partial, &mut clipped, &mut got);
        assert_eq!(got.last().unwrap(), "[d] crlf");
    }

    #[test]
    fn a_writer_with_no_newline_cannot_grow_the_carry_without_bound() {
        // The carry is the one buffer a WRITER controls the size of. A megabyte with no '\n' must
        // cost LOG_MAX_LINE of RAM, not a megabyte, and the eventual entry must say it was clipped.
        let (mut partial, mut clipped) = (Vec::new(), false);
        let mut got: Vec<(usize, bool)> = Vec::new();
        let feed = |chunk: &[u8], partial: &mut Vec<u8>, clipped: &mut bool, got: &mut Vec<(usize, bool)>| {
            split_log_lines(chunk, 0, partial, clipped, |line, t, _end| got.push((line.len(), t)));
        };
        for _ in 0..128 {
            feed(&vec![b'x'; 8192], &mut partial, &mut clipped, &mut got);
            assert!(partial.len() <= p::LOG_MAX_LINE, "carry grew to {}", partial.len());
        }
        assert!(got.is_empty(), "nothing is emitted until a newline arrives");
        feed(b"\ntail\n", &mut partial, &mut clipped, &mut got);
        assert_eq!(got, [(p::LOG_MAX_LINE, true), (4, false)]);
        assert!(!clipped, "the clip flag must not leak into the NEXT line");
    }

    #[test]
    fn enabling_streams_the_whole_file_from_offset_zero_then_follows_eof() {
        // "Backfill" is not a separate opcode: the file is small by construction, so streaming from
        // offset 0 IS everything since boot. Then it must follow, not re-send.
        let (mut d, path) = td_log(p::LOG_SRC_AIRPLAYD, "backfill");
        append(&path, "[carplayd] boot\n[carplayd] pair ok\n");
        log_tick_now(&mut d);
        let v = log_sent(&mut d);
        assert_eq!(log_lines(&v), ["[carplayd] boot", "[carplayd] pair ok"]);
        assert!(v.iter().all(|(s, _, _)| *s == p::LOG_SRC_AIRPLAYD), "entries carry their source id");

        log_tick_now(&mut d);
        assert!(log_sent(&mut d).is_empty(), "EOF with no new bytes must send nothing");

        append(&path, "[carplayd] RECORD\n");
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)), ["[carplayd] RECORD"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn lines_present_at_open_time_are_flagged_backfill_and_live_lines_are_not() {
        // The device-proven defect: a re-enable re-streamed the WHOLE file with no way to tell
        // "already happened" from "happening now". Everything up to the size at open time must
        // carry LOG_F_BACKFILL; anything appended after that, on the SAME pass or a later tick,
        // must not.
        let (mut d, path) = td_log(p::LOG_SRC_AIRPLAYD, "backfillflag");
        append(&path, "[carplayd] boot\n[carplayd] pair ok\n");
        log_tick_now(&mut d);
        let v = log_sent(&mut d);
        let lines: Vec<&(u8, u8, Vec<u8>)> = v.iter().filter(|(s, _, _)| *s == p::LOG_SRC_AIRPLAYD).collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines.iter().all(|(_, f, _)| f & p::LOG_F_BACKFILL != 0),
            "everything already on disk at open time is backfill"
        );

        append(&path, "[carplayd] RECORD\n");
        log_tick_now(&mut d);
        let v2 = log_sent(&mut d);
        let (_, f, t) = &v2.iter().find(|(s, _, _)| *s == p::LOG_SRC_AIRPLAYD).unwrap();
        assert_eq!(String::from_utf8_lossy(t), "[carplayd] RECORD");
        assert_eq!(f & p::LOG_F_BACKFILL, 0, "a line appended after open time is live");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_write_time_stamped_line_uses_its_own_clock_and_strips_the_prefix() {
        // `@<unix_ms> ` (docs/carplay/01_OCBM_PROTOCOL.md CH_LOG): a writer that knows exactly
        // when a burst happened must be able to say so, rather than every line in the burst
        // landing on the one millisecond the tailer happened to read it.
        let (mut d, path) = td_log(p::LOG_SRC_IAP2D, "stamped");
        append(&path, "@1234567890123 [iap2d] numeric-comparison code = 874736\n[iap2d] unstamped\n");
        log_tick_now(&mut d);
        let v = log_sent(&mut d);
        let lines: Vec<&(u8, u8, Vec<u8>)> = v.iter().filter(|(s, _, _)| *s == p::LOG_SRC_IAP2D).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(String::from_utf8_lossy(&lines[0].2), "[iap2d] numeric-comparison code = 874736");
        assert_eq!(String::from_utf8_lossy(&lines[1].2), "[iap2d] unstamped");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parse_log_stamp_rejects_non_convention_prefixes() {
        assert_eq!(parse_log_stamp(b"@123 rest"), Some((123, &b"rest"[..])));
        assert_eq!(parse_log_stamp(b"no-at-sign here"), None);
        assert_eq!(parse_log_stamp(b"@nodigits x"), None);
        assert_eq!(parse_log_stamp(b"@123nospace"), None);
        assert_eq!(parse_log_stamp(b"@"), None);
    }

    #[test]
    fn an_in_place_truncation_restarts_the_source_at_zero_and_says_so() {
        // `bound_logs` rewrites the per-daemon logs in place (tail -c into the SAME inode). Read as
        // a shrink, that must restart at 0 — the alternative is seeking past EOF and streaming
        // nothing for the rest of the session, which is silent and unrecoverable.
        let (mut d, path) = td_log(p::LOG_SRC_IAP2D, "shrink");
        append(&path, "[iap2d] a\n[iap2d] b\n");
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)).len(), 2);

        std::fs::write(&path, "[iap2d] c\n").unwrap(); // truncate + rewrite, same inode
        log_tick_now(&mut d);
        let v = log_sent(&mut d);
        assert_eq!(log_lines(&v), ["[iap2d] c"]);
        assert!(notes(&v).iter().any(|n| n.contains("iap2d") && n.contains("truncated externally")));
        assert_eq!(d.log.srcs[0].off, "[iap2d] c\n".len() as u64);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_tail_only_source_that_disappears_and_comes_back_resumes_at_zero() {
        // The reaped-and-recreated case. Our open fd keeps the OLD inode alive, so without the
        // identity check the source reads EOF forever against a live new file — a daemon whose log
        // was rotated away would go permanently silent to the host with no error anywhere.
        let (mut d, path) = td_log(p::LOG_SRC_BT, "reap");
        append(&path, "[bt] first\n");
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)), ["[bt] first"]);

        std::fs::remove_file(&path).unwrap();
        log_tick_now(&mut d);
        let v = log_sent(&mut d);
        assert!(log_lines(&v).is_empty(), "an absent file yields no lines");
        assert!(notes(&v).iter().any(|n| n.contains("replaced or reaped")));
        assert!(d.log.srcs[0].fd.is_none(), "the stale inode must be let go");

        append(&path, "[bt] second\n"); // reappears as a NEW inode
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)), ["[bt] second"]);
        // And it keeps following the new file, rather than one-shotting it.
        append(&path, "[bt] third\n");
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)), ["[bt] third"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_cap_rotates_only_the_staged_source_and_only_once_it_is_all_streamed() {
        // (a) of the cap contract. The rotation must not eat lines the host has not seen, and it
        // must actually happen — /tmp is tmpfs, and this file is staging, not storage.
        let (mut d, path) = td_log(p::LOG_SRC_BOX, "cap");
        d.log.cap = 64;
        append(&path, &"[x] 0123456789\n".repeat(8)); // 120 B > cap
        log_tick_now(&mut d);
        let v = log_sent(&mut d);
        assert_eq!(log_lines(&v).len(), 8, "every line is streamed BEFORE the rotation");
        assert!(notes(&v).iter().any(|n| n.contains("rotated 120 bytes") && n.contains("(0 not streamed)")));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "the file must be emptied");
        assert_eq!(d.log.srcs[0].off, 0);

        // O_APPEND writers keep working across the ftruncate, and the tailer picks up where they
        // now write instead of leaving a hole.
        append(&path, "[x] after\n");
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)), ["[x] after"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_tail_only_source_over_the_cap_is_never_truncated() {
        // The supervisor PARSES these files (grep -q Identified, tail -1 stall checks) and owns
        // their lifecycle. Truncating one from here would race a check the session depends on.
        let (mut d, path) = td_log(p::LOG_SRC_AIRPLAYD, "notrunc");
        d.log.cap = 16;
        append(&path, &"[carplayd] line\n".repeat(20)); // 320 B, way over
        log_tick_now(&mut d);
        assert_eq!(log_lines(&log_sent(&mut d)).len(), 20);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 320, "must be left alone");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn while_disabled_the_staged_log_is_still_capped_and_marked() {
        // (b) of the cap contract, and the reason log_tick runs unsubscribed at all: an idle box
        // with no host is where this file spends most of its life growing.
        let (mut d, path) = td_log(p::LOG_SRC_BOX, "idlecap");
        d.log.enabled = false;
        d.log.cap = 32;
        append(&path, &"[x] 0123456789\n".repeat(4)); // 60 B > cap
        // The rotate path opens LOG_FILE itself, so point the test at it only if that is safe:
        // instead assert the decision, which is what this test owns.
        assert!(std::fs::metadata(&path).unwrap().len() > d.log.cap_bytes());
        log_tick_now(&mut d);
        assert!(log_sent(&mut d).is_empty(), "disabled means NOTHING goes on the wire");
        assert!(d.log.srcs[0].fd.is_none(), "and no fd is held open");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_queue_cap_drops_the_oldest_lines_and_reports_them_per_source() {
        // A stalled host must cost a REPORTED gap, not the box's RAM — and the report has to name
        // which file lost lines, or it tells the reader nothing actionable.
        let (mut d, path) = td_log(p::LOG_SRC_IAP2D, "drop");
        // Fill well past LOG_QUEUE_CAP in one tick: 8 KB read budget per tick, so pump ticks.
        let line = format!("[iap2d] {}\n", "y".repeat(200));
        append(&path, &line.repeat(600)); // ~125 KB
        for _ in 0..40 {
            log_tick_now(&mut d);
        }
        assert!(
            d.log.pending.len() + d.out_log.len() <= LOG_QUEUE_CAP,
            "the log path must stay under its cap, not grow with the backlog"
        );
        let v = log_sent(&mut d);
        // Drain what fit, then flush once more so the pending drop report is framed.
        log_tick_now(&mut d);
        let v2 = log_sent(&mut d);
        let reports: Vec<(u8, u32)> = v
            .iter()
            .chain(v2.iter())
            .filter(|(_, f, _)| *f & p::LOG_F_DROPPED != 0)
            .map(|(s, _, t)| (*s, u32::from_le_bytes(t.as_slice().try_into().unwrap())))
            .collect();
        assert!(!reports.is_empty(), "lines were dropped and never reported");
        assert!(reports.iter().all(|(s, n)| *s == p::LOG_SRC_IAP2D && *n > 0));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ct_pair_confirm_forwards_the_users_answer_to_the_wireless_daemon() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG (CT_SUBSCRIBE) with the others
        let l = std::net::TcpListener::bind(WIRELESS_CONTROL_ADDR).expect("test control port");
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE]);

        let line = |l: &std::net::TcpListener| {
            let (s, _) = l.accept().unwrap();
            let mut r = std::io::BufReader::new(s);
            let mut line = String::new();
            std::io::BufRead::read_line(&mut r, &mut line).unwrap();
            line
        };

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_PAIR_CONFIRM, 1]);
        assert_eq!(line(&l), "{\"cmd\":\"pair_answer\",\"accept\":true}\n");

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_PAIR_CONFIRM, 0]);
        assert_eq!(line(&l), "{\"cmd\":\"pair_answer\",\"accept\":false}\n");

        // Any non-zero byte is a yes (the host writes 1; a future client must not be able to mean
        // "cancel" with 2)...
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_PAIR_CONFIRM, 2]);
        assert_eq!(line(&l), "{\"cmd\":\"pair_answer\",\"accept\":true}\n");

        // ...but a TRUNCATED request is a CANCEL, never a pair: an unparseable frame must not be
        // able to complete a bond no human confirmed.
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_PAIR_CONFIRM]);
        assert_eq!(line(&l), "{\"cmd\":\"pair_answer\",\"accept\":false}\n");
    }

    #[test]
    fn a_pair_answer_with_no_wireless_daemon_listening_is_dropped_not_fatal() {
        // The poll loop carries the host heartbeats: an absent control port must cost a bounded
        // ECONNREFUSED and nothing else. (Nothing binds the test port here.)
        let _flag = presence_flag_lock();
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE]);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_PAIR_CONFIRM, 1]);
    }

    #[test]
    fn ct_log_ctl_arms_the_stream_and_ct_stop_disarms_it() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // Default OFF, and per-session like the cfg: a host that leaves must not leave a stream
        // running, and one that comes back re-arms and gets offset 0 again.
        let mut d = td();
        assert!(!d.log.enabled, "the default is off");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE]);

        let mut on = vec![p::CT_LOG_CTL, 1];
        on.extend_from_slice(&64u16.to_le_bytes());
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &on);
        assert!(d.log.enabled);
        assert_eq!(d.log.cap_bytes(), 64 * 1024);

        // cap_kb 0 means the protocol default, not "no cap".
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_LOG_CTL, 1, 0, 0]);
        assert_eq!(d.log.cap_bytes(), p::LOG_CAP_DEFAULT_KB as u64 * 1024);

        d.log.srcs[0].off = 4242; // pretend it streamed
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(!d.log.enabled, "CT_STOP must disarm it");
        assert_eq!(d.log.srcs[0].off, 0, "and a re-arm restarts from offset 0");
        assert!(d.log.pending.is_empty());

        // A truncated request reads as "disable", never as "leave it running".
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &on);
        assert!(d.log.enabled);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_LOG_CTL]);
        assert!(!d.log.enabled);
    }

    #[test]
    fn log_frames_never_exceed_the_declared_payload_bound() {
        // The host sizes its reader against LOG_MAX_FRAME; a frame over it would be a protocol lie.
        let (mut d, path) = td_log(p::LOG_SRC_BOX, "framesize");
        d.log.cap = 1 << 30; // no rotation in this test
        append(&path, &"[x] pack me\n".repeat(600));
        log_tick_now(&mut d);
        let mut r = p::Reassembler::new();
        r.push(&d.out_log.buf[d.out_log.cursor..]);
        let mut out = vec![0u8; p::MAX_PAYLOAD];
        let mut frames = 0;
        while let Some((ch, fl, n)) = r.next(&mut out) {
            assert_eq!(ch, p::CH_LOG);
            assert_eq!(fl, p::F_SOM | p::F_EOM, "every log frame is a whole message");
            assert!(n <= p::LOG_MAX_FRAME, "frame payload {n} over LOG_MAX_FRAME");
            frames += 1;
        }
        assert!(frames > 1, "8 KB of lines must pack into several frames");
        let _ = std::fs::remove_file(&path);
    }

    fn hello(inst: u32, label: &[u8]) -> Vec<u8> {
        let mut pl = vec![p::CT_HELLO, 1];
        pl.extend_from_slice(&inst.to_le_bytes());
        pl.extend_from_slice(label);
        pl
    }

    // ---- F_REPLAY on the state mirrors (2026-08-27) -------------------------------------------

    #[test]
    fn mirror_flags_marks_replay_only_when_there_was_no_prior_value() {
        assert_eq!(mirror_flags(false), p::F_SOM | p::F_EOM);
        assert_eq!(mirror_flags(true), p::F_SOM | p::F_EOM | p::F_REPLAY);
        // A receiver that does not know bit2 must still see a complete single frame.
        assert_ne!(mirror_flags(true) & p::F_SOM, 0);
        assert_ne!(mirror_flags(true) & p::F_EOM, 0);
    }

    // ---- CT_HELLO: host label + replacement detection (2026-08-27) ----------------------------

    #[test]
    fn hello_records_the_optional_host_label() {
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x1234_5678, b"gm-ccpa head unit"));
        assert_eq!(d.host_name.as_deref(), Some("gm-ccpa head unit"));
        assert_eq!(d.host_instance, Some(0x1234_5678));
    }

    #[test]
    fn hello_without_a_label_leaves_host_name_unset() {
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(7, b""));
        assert_eq!(d.host_name, None);
    }

    #[test]
    fn hello_label_is_sanitised_and_bounded() {
        let mut d = td();
        let mut label = b"ab\ncd\x00ef".to_vec();
        label.extend(std::iter::repeat_n(b'x', 200));
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(9, &label));
        let n = d.host_name.clone().unwrap();
        assert!(!n.chars().any(|c| c.is_control()), "control chars must be stripped: {n:?}");
        assert!(n.chars().count() <= 64, "label must be bounded, got {}", n.chars().count());
    }

    #[test]
    fn hello_label_survives_into_mgmt_info_json() {
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(1, b"bench tool"));
        assert!(d.box_info_json().contains("\"host_name\":\"bench tool\""));
    }

    /// 2026-09-05: a host that heartbeats into a daemon that never saw it SUBSCRIBE (the L2-restart
    /// shape) must be told, once per nudge window, that its subscription is not in force — and the
    /// nudge must be spent by a SUBSCRIBE so a live session never sees it.
    #[test]
    fn heartbeat_from_an_unsubscribed_host_is_nudged_once_with_host_gone() {
        let _flag = presence_flag_lock();
        let mut d = td();
        assert!(!d.subscribed);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]);
        let out = sent(&mut d);
        assert_eq!(out.len(), 1, "first unsubscribed beat → exactly one nudge: {out:?}");
        assert_eq!(out[0].0, p::CH_CTRL);
        assert_eq!(out[0].2, vec![p::CT_SESSION_EVENT, p::SEV_HOST_GONE]);
        assert!(!d.present, "a nudge must not touch presence — it never rose");
        // Subsequent beats inside the window are silent (1 Hz beats must not become 1 Hz nudges).
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]);
        assert!(sent(&mut d).is_empty(), "beats inside the nudge window are silent");
        // Past the window, the host is nudged again.
        d.hb_unsub_nudged_at = Some(Instant::now() - HB_UNSUBSCRIBED_NUDGE);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]);
        let out = sent(&mut d);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].2, vec![p::CT_SESSION_EVENT, p::SEV_HOST_GONE]);
        // A SUBSCRIBE spends the nudge — driven through `handle()`, NOT by setting the fields.
        //
        // The first cut of this test set `subscribed`/`hb_unsub_nudged_at` by hand, which meant it
        // passed with the reset at the CT_SUBSCRIBE site DELETED (proved by mutation during review,
        // 2026-09-05). That is the reset that matters: without it, nudge → SUBSCRIBE → go_idle →
        // an unsubscribed beat inside the old 30 s window is met with silence, i.e. up to 30 more
        // seconds of exactly the blackout this fix exists to end. Drive the real frame so the test
        // is pinned to the production path.
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(d.subscribed, "CT_SUBSCRIBE must mark the daemon subscribed");
        assert!(
            d.hb_unsub_nudged_at.is_none(),
            "CT_SUBSCRIBE must SPEND the nudge stamp — otherwise a later go_idle leaves the host \
             un-nudged for the remainder of the old window"
        );
        let _ = sent(&mut d); // drain whatever SUBSCRIBE emitted; this test is about the nudge
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]);
        assert!(
            sent(&mut d).iter().all(|f| f.2 != vec![p::CT_SESSION_EVENT, p::SEV_HOST_GONE]),
            "a subscribed host must never be told GONE for a heartbeat"
        );

        // And the case the hand-set version could not see: after the session goes idle, the very
        // next unsubscribed beat must nudge IMMEDIATELY, not wait out the stamp from before the
        // SUBSCRIBE. This is what fails if the reset at the CT_SUBSCRIBE site is removed.
        d.go_idle(false);
        assert!(!d.subscribed, "go_idle must leave the daemon unsubscribed");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]);
        let out = sent(&mut d);
        assert!(
            out.iter().any(|f| f.2 == vec![p::CT_SESSION_EVENT, p::SEV_HOST_GONE]),
            "the first unsubscribed beat AFTER a subscribe/idle cycle must nudge immediately: {out:?}"
        );
    }

    #[test]
    fn hello_after_a_clean_stop_is_not_a_replacement() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // A clean CT_STOP ends the session outright, so the next host's HELLO meets an IDLE box.
        // It must not be classified as a REPLACEMENT: that latches `host_replaced`, and the
        // SUBSCRIBE after it would answer with a silent presence re-arm (wireless_down/up) on top
        // of the teardown CT_STOP already performed.
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_AAAA, b""));
        // Presence is established by CT_SUBSCRIBE, not CT_HELLO; short-circuit to a live session.
        d.present = true;
        d.subscribed = true;
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(!d.present, "CT_STOP must drop presence immediately — no grace");
        assert!(!d.subscribed);

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xBBBB_BBBB, b""));
        assert!(!d.host_replaced, "a relaunch after a clean STOP is a fresh attach, not a replacement");
        assert_eq!(d.host_instance, Some(0xBBBB_BBBB));
    }

    #[test]
    fn ct_stop_takes_the_same_teardown_path_as_a_lost_heartbeat() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // The behaviour this locks: a clean host close and a heartbeat-loss host-gone must leave the
        // daemon in the SAME state, because the supervisor's complete wireless teardown is driven off
        // the /tmp/host_present 1->0 edge both of them write. The only sanctioned difference is the
        // CH_CTRL SEV_HOST_GONE, which CT_STOP suppresses (the host has already detached — go_idle).
        let live = |d: &mut Daemon| {
            d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
            d.host_replaced = true; // latched state a teardown must not leave behind
            assert!(d.present && d.subscribed);
        };

        let mut stopped = td();
        live(&mut stopped);
        stopped.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);

        let mut lost = td();
        live(&mut lost);
        lost.last_hb = Some(Instant::now() - HEARTBEAT_GRACE - Duration::from_secs(1));
        lost.presence_tick(Instant::now());

        for d in [&stopped, &lost] {
            assert!(!d.present, "presence must be down");
            assert!(!d.subscribed, "the subscription must be down");
            assert!(d.cfg.is_empty(), "the ephemeral cfg must be gone");
            assert!(!d.host_replaced, "a latched replacement must not outlive the session");
            assert!(d.rearm_deadline.is_none());
            assert!(!d.log.enabled, "the log stream must be disarmed");
            assert!(d.mic_sock.is_none() && d.input_sock.is_none());
        }
        // ...and the flag the supervisor actually reads says GONE. Safe to assert on the shared path
        // because `presence_flag_lock` is held: `lost` wrote it last, and it wrote 0.
        assert_eq!(std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(), "0");
    }

    #[test]
    fn a_subscribe_racing_its_own_gone_edge_holds_the_flag_down_for_rearm_hold() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // THE REGRESSION THIS GUARDS: the supervisor samples /tmp/host_present at 1 Hz and acts on
        // EDGES. Now that CT_STOP tears down immediately, a scripted quit->relaunch writes 0 then 1
        // between two samples; the supervisor reads 1 -> 1, runs no teardown and no bring-up, and the
        // new host ends up subscribed against the dead session's carplayd. So a raise that lands
        // inside REARM_HOLD of the GONE edge must leave the flag at 0 and let presence_tick raise it.
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        let gone_at = d.present_cleared_at.expect("CT_STOP must stamp the GONE edge");

        // Relaunch 100 ms later: present + signalled at once, but the FLAG write is deferred to
        // exactly REARM_HOLD after the edge — not after the SUBSCRIBE.
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(d.present, "the host is present immediately — only the flag waits");
        assert_eq!(d.rearm_deadline, Some(gone_at + REARM_HOLD));

        // A second SUBSCRIBE inside the hold must not re-arm: one 0->1 edge, one bring-up.
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert_eq!(d.rearm_deadline, Some(gone_at + REARM_HOLD), "no double bring-up");

        // At the deadline presence_tick performs the single raise and disarms.
        d.presence_tick(gone_at + REARM_HOLD);
        assert!(d.rearm_deadline.is_none());
        assert!(d.present);
    }

    #[test]
    fn a_subscribe_long_after_the_gone_edge_raises_presence_immediately() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // The mirror case: the supervisor has certainly sampled the 0, so holding the flag down any
        // longer would just delay the session for nothing.
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        d.present_cleared_at = Some(Instant::now() - REARM_HOLD - Duration::from_secs(1));

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(d.present);
        assert!(d.rearm_deadline.is_none(), "an already-visible GONE edge needs no hold");
    }

    /// The connect timeline's origin (box_common::timeline::ORIGIN): the uptime each time the flag goes to 1, when it
    /// really goes (a held raise at its deadline), and never as it goes to 0.
    #[test]
    fn the_timeline_origin_is_stamped_as_the_flag_goes_to_1() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        let origin = || box_common::timeline::read_origin(HOST_PRESENT_UPTIME);
        let _ = std::fs::remove_file(HOST_PRESENT_UPTIME);
        let mut d = td();
        let before = box_common::timeline::now_ms().unwrap();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        let first = origin().expect("stamped as the flag went to 1");
        assert!(first >= before && first <= box_common::timeline::now_ms().unwrap());
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert_eq!(origin(), Some(first), "not as it went to 0");
        let gone_at = d.present_cleared_at.expect("CT_STOP must stamp the GONE edge");
        let _ = std::fs::remove_file(HOST_PRESENT_UPTIME);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert_eq!(origin(), None, "a raise held for REARM_HOLD has not reached the flag");
        d.presence_tick(gone_at + REARM_HOLD);
        assert!(origin().is_some(), "stamped when the held raise reaches the flag");
        let _ = std::fs::remove_file(HOST_PRESENT_UPTIME);
    }

    #[test]
    fn hello_from_a_new_nonce_on_a_live_session_is_a_replacement() {
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_AAAA, b""));
        d.present = true;
        d.subscribed = true; // never STOPped: the predecessor died
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xBBBB_BBBB, b""));
        assert!(d.host_replaced, "a died-without-STOP predecessor must still be detected");
    }

    #[test]
    fn hello_with_a_zero_nonce_never_triggers_replacement() {
        // 0 means "not supplied" -- older hosts opt out and must keep the old blind behaviour.
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_AAAA, b""));
        d.present = true;
        d.subscribed = true;
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0, b""));
        assert!(!d.host_replaced);
        assert_eq!(d.host_instance, Some(0xAAAA_AAAA), "0 must not overwrite a real nonce");
    }

    #[test]
    fn a_same_nonce_hello_on_a_live_session_rekeys_at_its_subscribe() {
        let _flag = presence_flag_lock(); // CT_SUBSCRIBE writes the presence flag
        // The 10 Nov bridge-update bench: the bridge app restarted, Carlink's link came back about a
        // second later with the same nonce, and the session went on with no video key for that link.
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_AAAA, b""));
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(d.present && d.subscribed);
        assert!(!d.rekey_av, "a first attach has nothing to re-key");

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(!d.rekey_av, "a config re-push without a HELLO keeps its keys");

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_AAAA, b""));
        assert!(d.host_reattached && !d.host_replaced);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(d.rekey_av, "the reattached host's SUBSCRIBE must ask for fresh keys");
        assert!(!d.host_reattached, "the latch is spent");
    }

    #[test]
    fn a_replacement_rearms_instead_of_rekeying() {
        let _flag = presence_flag_lock(); // CT_SUBSCRIBE writes the presence flag
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_AAAA, b""));
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xBBBB_BBBB, b""));
        assert!(d.host_replaced && !d.host_reattached, "a new nonce is a replacement, not a reattach");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert!(!d.rekey_av, "the re-arm brings a new carplayd, which keys its own seams");
    }

    #[test]
    fn rekey_closes_the_keyed_av_producers_and_keeps_metadata() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("test seam port");
        let mut d = td();
        let mut producers = Vec::new();
        for ch in [p::CH_VIDEO, p::CH_ALT_VIDEO, p::CH_MEDIA_AUDIO, p::CH_ALT_AUDIO, p::CH_METADATA] {
            producers.push((std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap(), ch));
            d.av_conns.push((l.accept().unwrap().0, ch, false));
        }
        assert_eq!(d.rekey_av_seams(), 4);
        assert_eq!(d.av_conns.iter().map(|(_, ch, _)| *ch).collect::<Vec<_>>(), [p::CH_METADATA]);
        // Each closed producer sees its seam end, which is what makes carplayd reconnect and re-key.
        for (mut s, ch) in producers {
            s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
            let closed = matches!(std::io::Read::read(&mut s, &mut [0u8; 1]), Ok(0));
            assert_eq!(closed, ch != p::CH_METADATA, "channel {ch:#06x}");
        }
    }

    #[test]
    fn hello_clears_the_console_queue_too_so_the_ack_is_not_spliced_mid_frame() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // out_console is the one queue that can be resting MID-FRAME (a `dmesg -w` flood against a
        // stalled host reader). Dropping `wire_owner` without emptying it makes the next drain start
        // at out_hi and write HELLO_ACK into the middle of that console frame -- the host's
        // reassembler swallows the ACK as payload, which is the desync this resync exists to prevent.
        let mut d = td();
        d.send(p::CH_CONSOLE, p::F_SOM | p::F_EOM, b"unread console flood");
        d.wire_owner = Some(Wire::Console);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xC0FF_EE00, b""));
        assert!(d.out_console.is_empty(), "a stale console frame must not outlive the HELLO resync");
        assert!(d.wire_owner.is_none());
    }

    // ---- go_idle(notify_host) (2026-08-27) ----------------------------------------------------

    #[test]
    fn go_idle_signalled_tells_the_host_it_went_away() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        let mut d = td();
        d.present = true;
        d.subscribed = true;
        let _ = sent(&mut d);
        d.go_idle(true);
        let gone = sent(&mut d);
        assert!(
            gone.iter().any(|(ch, _, pl)| *ch == p::CH_CTRL
                && pl.as_slice() == [p::CT_SESSION_EVENT, p::SEV_HOST_GONE]),
            "heartbeat-loss teardown must emit SEV_HOST_GONE -- it is the stalled host's only cue"
        );
        assert!(!d.present && !d.subscribed);
    }

    #[test]
    fn go_idle_silent_emits_nothing_but_still_drops_presence() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // On clean-STOP-grace expiry the host has already detached. The frame would sit in the
        // gadget FIFO and be the FIRST thing the NEXT host reads, which reads as "the box dropped
        // us" on a link that just came up.
        let mut d = td();
        d.present = true;
        d.subscribed = true;
        let _ = sent(&mut d);
        d.go_idle(false);
        assert!(sent(&mut d).is_empty(), "silent teardown must queue no CTRL frame");
        assert!(!d.present, "presence must still drop -- the supervisor needs the GONE edge");
        assert!(!d.subscribed);
    }

    #[test]
    fn go_idle_clears_a_pending_rearm_so_presence_cannot_be_reasserted_after_teardown() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // `rearm_presence_silently` dips HOST_PRESENT_FLAG and arms a deadline; `presence_tick`
        // restores the flag when it elapses. If a teardown lands in between, restoring would
        // reassert presence for a host already declared GONE -- and the supervisor's L2/L3
        // escalation treats that flag as authoritative.
        for notify in [true, false] {
            let mut d = td();
            d.present = true;
            d.subscribed = true;
            d.rearm_presence_silently();
            assert!(d.rearm_deadline.is_some());

            d.go_idle(notify);
            assert!(!d.present, "notify={notify}");
            assert!(d.rearm_deadline.is_none(), "a pending re-ARM must not outlive its session");

            // Even if one somehow survived, the restore must mirror `present`, never hardcode true.
            d.rearm_deadline = Some(Instant::now() - Duration::from_secs(1));
            d.presence_tick(Instant::now());
            assert_eq!(
                std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(),
                "0",
                "the flag must mirror daemon state, not the deadline"
            );
        }
    }

    #[test]
    fn go_idle_clears_the_latched_replacement_flag() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        // host_replaced is latched at CT_HELLO and consumed only by CT_SUBSCRIBE. A host may send
        // HELLO and never subscribe, so a stale `true` could force an unwanted re-arm much later.
        for notify in [true, false] {
            let mut d = td();
            d.host_replaced = true;
            d.host_instance = Some(1);
            d.go_idle(notify);
            assert!(!d.host_replaced, "notify={notify}");
        }
    }

    #[test]
    fn go_idle_clears_the_reattach_latch_and_a_pending_rekey() {
        let _flag = presence_flag_lock(); // shares HOST_PRESENT_FLAG with every other presence test
        for notify in [true, false] {
            let mut d = td();
            d.host_reattached = true;
            d.rekey_av = true;
            d.go_idle(notify);
            assert!(!d.host_reattached && !d.rekey_av, "notify={notify}");
        }
    }

    // ---- CT_BOX_HEALTH (2026-08-27) -----------------------------------------------------------

    #[test]
    fn box_health_is_silent_while_unsubscribed() {
        let mut d = td();
        d.box_health_tick(Instant::now());
        assert!(sent(&mut d).is_empty());
        assert_eq!(d.box_health, None);
    }

    #[test]
    fn box_health_first_emission_is_flagged_as_a_replay_then_stays_quiet() {
        let mut d = td();
        d.subscribed = true;
        d.box_health_tick(Instant::now());
        let f = sent(&mut d);
        assert_eq!(f.len(), 1, "a fresh subscriber must be told the current health");
        assert_eq!(f[0].0, p::CH_CTRL);
        assert_eq!(f[0].2[0], p::CT_BOX_HEALTH);
        assert_eq!(f[0].2.len(), 2, "payload is [CT_BOX_HEALTH][flags]");
        assert_ne!(f[0].1 & p::F_REPLAY, 0, "the first value is a replay, not a change");

        // Throttled, and unchanged health is not re-sent.
        d.box_health_tick(Instant::now());
        assert!(sent(&mut d).is_empty());
        d.last_box_health_check = None;
        d.box_health_tick(Instant::now());
        assert!(sent(&mut d).is_empty(), "only CHANGES go on the wire after the first");
    }

    #[test]
    fn box_health_change_is_sent_without_the_replay_flag() {
        let mut d = td();
        d.subscribed = true;
        d.box_health_tick(Instant::now());
        let first = d.box_health.unwrap();
        let _ = sent(&mut d);
        d.box_health = Some(!first); // pretend the previous sample differed
        d.last_box_health_check = None;
        d.box_health_tick(Instant::now());
        let f = sent(&mut d);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].1 & p::F_REPLAY, 0, "a real change must NOT be marked replay");
        assert_eq!(f[0].1, p::F_SOM | p::F_EOM);
    }

    #[test]
    fn pair_window_payload_becomes_one_btd_line() {
        assert_eq!(pair_window_request(&120u16.to_le_bytes()).unwrap(), "{\"cmd\":\"pair_window\",\"seconds\":120}\n");
        assert_eq!(pair_window_request(&0u16.to_le_bytes()).unwrap(), "{\"cmd\":\"pair_window\",\"seconds\":0}\n");
        assert_eq!(pair_window_request(&u16::MAX.to_le_bytes()).unwrap(), "{\"cmd\":\"pair_window\",\"seconds\":300}\n");
        assert!(pair_window_request(&[]).is_none());
        assert!(pair_window_request(&[1, 2, 3]).is_none());
    }

    #[test]
    fn box_health_bits_do_not_collide() {
        let all = [
            p::BH_HCI_PRESENT, p::BH_SSP, p::BH_IAP2D, p::BH_AIRPLAYD,
            p::BH_CARPLAY_WIRELESS, p::BH_WLAN_AP, p::BH_ROOTFS_OK, p::BH_PAIR_WINDOW,
        ];
        let mut seen = 0u8;
        for b in all {
            assert_eq!(b.count_ones(), 1, "each health bit must be a single bit");
            assert_eq!(seen & b, 0, "health bits must not overlap");
            seen |= b;
        }
    }

    /// Frame a CH_FILE sub-frame exactly as the host does, push it through a real
    /// Reassembler, pop it, and hand the payload to FileState — the full wire path.
    fn feed(
        fs: &mut FileState,
        reasm: &mut p::Reassembler,
        seq: &mut u32,
        pl: &[u8],
    ) -> Option<(u8, u32, u32)> {
        let mut buf = vec![0u8; p::HDR_LEN + pl.len()];
        let n = p::frame(&mut buf, p::CH_FILE, p::F_SOM | p::F_EOM, *seq, pl);
        *seq = seq.wrapping_add(1);
        reasm.push(&buf[..n]);
        let mut out = vec![0u8; p::MAX_PAYLOAD];
        let (ch, _fl, l) = reasm.next(&mut out).expect("complete frame");
        assert_eq!(ch, p::CH_FILE);
        fs.on_frame(&out[..l])
    }

    #[test]
    fn file_push_roundtrip_content_and_mode() {
        let dir = std::env::temp_dir().join(format!("ocbmd_ft_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("iap2d").to_str().unwrap().to_string();

        let data: Vec<u8> = (0..40_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let crc = p::crc32(&data);
        let size = data.len() as u32;

        let mut fs = FileState::default();
        let mut reasm = p::Reassembler::new();
        let mut seq = 0u32;

        let mut open = vec![p::FILE_OPEN];
        open.extend_from_slice(&0o755u32.to_le_bytes());
        open.extend_from_slice(dest.as_bytes());
        assert_eq!(
            feed(&mut fs, &mut reasm, &mut seq, &open),
            Some((p::FILE_OK, 0, 0))
        );

        for part in data.chunks(9000) {
            let mut d = vec![p::FILE_DATA];
            d.extend_from_slice(part);
            assert_eq!(feed(&mut fs, &mut reasm, &mut seq, &d), None); // silent accept
        }

        let mut close = vec![p::FILE_CLOSE];
        close.extend_from_slice(&crc.to_le_bytes());
        close.extend_from_slice(&size.to_le_bytes());
        assert_eq!(
            feed(&mut fs, &mut reasm, &mut seq, &close),
            Some((p::FILE_OK, crc, size))
        );

        assert_eq!(std::fs::read(&dest).unwrap(), data); // content byte-identical
        assert!(!std::path::Path::new(&format!("{}.ocbm.part", dest)).exists()); // temp gone
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755); // exec bit set (fixes the deploy gotcha)

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_push_crc_mismatch_is_rejected_atomically() {
        let dir = std::env::temp_dir().join(format!("ocbmd_ftbad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("bad").to_str().unwrap().to_string();

        let mut fs = FileState::default();
        let mut reasm = p::Reassembler::new();
        let mut seq = 0u32;

        let mut open = vec![p::FILE_OPEN];
        open.extend_from_slice(&0o644u32.to_le_bytes());
        open.extend_from_slice(dest.as_bytes());
        assert_eq!(
            feed(&mut fs, &mut reasm, &mut seq, &open),
            Some((p::FILE_OK, 0, 0))
        );

        let mut d = vec![p::FILE_DATA];
        d.extend_from_slice(b"hello world");
        feed(&mut fs, &mut reasm, &mut seq, &d);

        let mut close = vec![p::FILE_CLOSE];
        close.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes()); // wrong crc
        close.extend_from_slice(&11u32.to_le_bytes());
        assert!(matches!(
            feed(&mut fs, &mut reasm, &mut seq, &close),
            Some((p::FILE_ERR_VERIFY, _, 11))
        ));

        // a failed transfer leaves nothing behind — no dest, no temp
        assert!(!std::path::Path::new(&dest).exists());
        assert!(!std::path::Path::new(&format!("{}.ocbm.part", dest)).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_push_truncated_close_is_rejected() {
        // A FILE_CLOSE too short to carry crc+size (opcode only) must be rejected as a verify
        // failure — the old (0,0) default let a malformed close verify an empty transfer as OK.
        let dir = std::env::temp_dir().join(format!("ocbmd_fttrunc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("trunc").to_str().unwrap().to_string();

        let mut fs = FileState::default();
        let mut reasm = p::Reassembler::new();
        let mut seq = 0u32;

        let mut open = vec![p::FILE_OPEN];
        open.extend_from_slice(&0o644u32.to_le_bytes());
        open.extend_from_slice(dest.as_bytes());
        assert_eq!(
            feed(&mut fs, &mut reasm, &mut seq, &open),
            Some((p::FILE_OK, 0, 0))
        );

        // 1-byte close: no crc/size fields at all
        assert!(matches!(
            feed(&mut fs, &mut reasm, &mut seq, &[p::FILE_CLOSE]),
            Some((p::FILE_ERR_VERIFY, _, _))
        ));

        // a rejected transfer leaves nothing behind — no dest, no temp
        assert!(!std::path::Path::new(&dest).exists());
        assert!(!std::path::Path::new(&format!("{}.ocbm.part", dest)).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- singleton pid lock -------------------------------------------------------------------

    #[test]
    fn a_second_pid_lock_on_the_same_path_is_refused() {
        // The guard has to hold against a SECOND PROCESS, but flock is per open-file-description,
        // so a second open()+flock in THIS process exercises exactly the same rejection — which is
        // what the race between ocbm_boot.sh's direct start and run_ocbmd.sh's respawn produces.
        let path = format!("/tmp/ocbmd_selftest_pid_{}.pid", std::process::id());
        std::fs::remove_file(&path).ok();

        let first = acquire_pid_lock(&path).expect("first instance must take the lock");
        let second = acquire_pid_lock(&path);
        assert!(
            matches!(&second, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "a second instance must be refused with WouldBlock, got {second:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim(),
            std::process::id().to_string(),
            "the holder's pid must be readable by a shell supervisor"
        );

        // Release-and-reacquire is deliberately NOT asserted here: it is kernel semantics, and a
        // sibling test's `hciconfig` spawn can hold an inherited copy of this fd for the fork/exec
        // window (O_CLOEXEC closes it only at exec), which made the assertion flake.
        unsafe { libc::close(first) };
        std::fs::remove_file(&path).ok();
    }

    // ---- fresh-session A/V resync ---------------------------------------------------------------

    #[test]
    fn subscribe_clears_the_av_queues_and_releases_an_av_wire_owner() {
        let _flag = presence_flag_lock(); // CT_SUBSCRIBE writes the presence flag
        let mut d = td();
        // A previous session's tail, with the audio queue resting mid-frame (it owns the wire).
        d.out_video.buf.extend_from_slice(&[0u8; 7]);
        d.out_alt_video.buf.extend_from_slice(&[0u8; 4]);
        d.out_audio.buf.extend_from_slice(&[0u8; 5]);
        d.out_lo.buf.extend_from_slice(&[0u8; 6]);
        d.wire_owner = Some(Wire::Audio);

        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);

        assert!(d.out_video.is_empty(), "stale main-video tail must not reach the new host");
        assert!(d.out_alt_video.is_empty(), "stale cluster-video tail must not reach the new host");
        assert!(d.out_audio.is_empty(), "stale audio tail would splice onto the new producer's bytes");
        assert_eq!(
            d.wire_owner, None,
            "an A/V queue that owned the wire mid-frame must release it — drain() would otherwise \
             try to finish a frame the queue no longer holds"
        );
        // SUBSCRIBE is not HELLO: the reliable bulk queue is untouched.
        assert!(!d.out_lo.is_empty(), "CT_SUBSCRIBE must not discard reliable bulk");
    }

    #[test]
    fn subscribe_leaves_a_non_av_wire_owner_alone() {
        let _flag = presence_flag_lock();
        let mut d = td();
        // out_lo resting mid-frame: SUBSCRIBE does not clear it, so it must keep the wire. Clearing
        // the owner here would let the next drain() splice another queue into its half-written frame.
        d.out_lo.buf.extend_from_slice(&[0u8; 6]);
        d.wire_owner = Some(Wire::Lo);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE, b'x']);
        assert_eq!(d.wire_owner, Some(Wire::Lo));
    }

    // ---- periodic health line -----------------------------------------------------------------

    #[test]
    fn health_line_reports_every_queue_and_counter() {
        let mut d = td();
        d.out_hi.buf.extend_from_slice(&[0u8; 3]);
        d.out_audio.buf.extend_from_slice(&[0u8; 5]);
        d.out_video.buf.extend_from_slice(&[0u8; 7]);
        d.out_alt_video.buf.extend_from_slice(&[0u8; 4]); // both video lanes are summed
        d.out_console.buf.extend_from_slice(&[0u8; 1]);
        d.out_log.buf.extend_from_slice(&[0u8; 2]);
        d.out_lo.buf.extend_from_slice(&[0u8; 6]);
        d.av_dropped = 9;
        d.lo_dropped = 8;
        d.input_dropped = 7;
        d.log.dropped_internal = 2;
        d.log.srcs[0].dropped = 3;
        d.box_health = Some(0x2A);
        let now = Instant::now();
        d.last_hb = Some(now - Duration::from_secs(4));
        assert_eq!(
            d.health_line(now),
            "[ocbmd] health hi=3 audio=5 video=11 console=1 log=2 lo=6 \
             dropped=av:9,lo:8,log:5,input:7 hb_age=4s bh=0x2a"
        );
    }

    // ---- bt_probe sample encoding + staleness ---------------------------------------------------

    #[test]
    fn bt_sample_packs_and_unpacks_every_combination() {
        for hci in [false, true] {
            for ssp in [false, true] {
                for valid in [false, true] {
                    assert_eq!(bt_unpack(bt_pack(hci, ssp, valid)), (hci, ssp, valid));
                }
            }
        }
        // The three bits are independent and occupy the low three, so a decode never bleeds.
        assert_eq!(bt_pack(true, false, true), 0b101);
        assert_eq!(bt_pack(false, true, false), 0b010);
    }

    #[test]
    fn bt_sample_freshness_expires_at_the_cap_and_zero_means_never() {
        // 0 = the probe thread has never published (or failed to start): permanently stale, no
        // matter how early we ask. This is the case the `+1` in mono_ms() keeps unambiguous.
        assert!(!bt_sample_fresh(0, 0));
        assert!(!bt_sample_fresh(5_000, 0));
        assert!(!bt_sample_fresh(u64::MAX, 0));

        assert!(bt_sample_fresh(1_000, 1_000)); // same instant
        assert!(bt_sample_fresh(1_000 + BT_SAMPLE_MAX_AGE_MS, 1_000)); // exactly at the cap
        assert!(!bt_sample_fresh(1_001 + BT_SAMPLE_MAX_AGE_MS, 1_000)); // one ms past it

        // A stamp from the "future" (a reader that sampled mono_ms() before the writer stored its
        // own) must read fresh, not wrap into a huge age — hence saturating_sub.
        assert!(bt_sample_fresh(1_000, 1_005));
    }

    #[test]
    fn bt_snapshot_reports_unknown_as_not_up_when_stale() {
        let p = BtProbe::new();
        p.publish(true, true, true);
        assert_eq!(p.snapshot(), (true, true, true));

        // Wedged probe thread: the last sample said "controller up, SSP on", and once it ages out
        // neither bit may still be asserted at the host.
        p.stamp_ms.store(0, std::sync::atomic::Ordering::Release);
        assert_eq!(p.snapshot(), (false, false, false));

        // ssp_valid gates the SSP bit independently of freshness: never sampled != sampled-as-off.
        p.publish(true, true, false);
        assert_eq!(p.snapshot(), (true, false, true));
    }

    #[test]
    fn health_line_flags_a_stale_bt_probe() {
        let mut d = td();
        assert!(!d.health_line(Instant::now()).contains("probe_stale"));
        d.bt.stamp_ms.store(0, std::sync::atomic::Ordering::Release);
        let l = d.health_line(Instant::now());
        assert!(l.ends_with(" bh=- probe_stale=1"), "{l}");
        // And the health mirror drops BH_HCI_PRESENT rather than reporting a remembered value.
        d.bt.publish(true, true, true);
        d.bt.stamp_ms.store(0, std::sync::atomic::Ordering::Release);
        d.subscribed = true;
        d.box_health_tick(Instant::now());
        assert_eq!(d.box_health.unwrap() & (p::BH_HCI_PRESENT | p::BH_SSP), 0);
    }

    #[test]
    fn health_line_says_dash_when_there_is_no_heartbeat_or_health_yet() {
        let d = td();
        let l = d.health_line(Instant::now());
        assert!(l.contains(" hb_age=- "), "{l}");
        assert!(l.ends_with(" bh=-"), "{l}");
    }

    #[test]
    fn health_tick_logs_once_per_interval_and_resets_between_sessions() {
        let mut d = td();
        let t0 = Instant::now();

        // Unsubscribed: never logs.
        d.health_tick(t0);
        assert_eq!(d.last_health_log, None);

        d.subscribed = true;
        d.health_tick(t0);
        assert_eq!(d.last_health_log, Some(t0), "first tick of a session logs immediately");

        // Every subsequent poll wake (thousands/sec during A/V) must be a no-op until the interval.
        d.health_tick(t0 + Duration::from_millis(1));
        d.health_tick(t0 + HEALTH_LOG_INTERVAL - Duration::from_millis(1));
        assert_eq!(d.last_health_log, Some(t0), "one line per interval, not per tick");

        let t1 = t0 + HEALTH_LOG_INTERVAL;
        d.health_tick(t1);
        assert_eq!(d.last_health_log, Some(t1));

        // Teardown clears the throttle so the next session does not wait out this one's deadline.
        d.subscribed = false;
        d.health_tick(t1 + Duration::from_millis(1));
        assert_eq!(d.last_health_log, None);
    }

    /// The health bits are keyed on the name a daemon is INVOKED as, not the file it executes.
    /// `/proc/<pid>/exe` resolves through symlinks to the real file, so under a multicall image
    /// (or any rename) every daemon read as absent while projection worked — CT_BOX_HEALTH and
    /// MGMT_INFO both go dark. `comm`/argv[0] follow the invoked path instead, which is also what
    /// session_supervisor.sh's pgrep/pkill patterns match, so the two agree by construction.
    #[test]
    fn proc_name_matching_survives_comm_truncation_and_symlinks() {
        // Short names: comm is exact.
        assert!(proc_name_matches("ocbmd", "ocbmd", "ocbmd"));
        assert!(proc_name_matches("iap2d", "iap2d", "iap2d"));

        // "btd" is 16 bytes; the kernel gives back 15.
        assert!(proc_name_matches("carplay-wireles", "btd", "btd"));

        // argv[0] carries the full invoked path — match on its basename.
        assert!(proc_name_matches("carplayd", "carplayd", "carplayd"));

        // A multicall image invoked through /usr/sbin/<name>: comm is the symlink basename.
        assert!(proc_name_matches("iap2d", "iap2d", "iap2d"));

        // Negative cases: a different daemon, and the wrapper script that merely mentions the name.
        assert!(!proc_name_matches("ocbmd", "ocbmd", "carplayd"));
        assert!(!proc_name_matches("run_ocbmd.sh", "run_ocbmd.sh", "ocbmd"));
        assert!(!proc_name_matches("", "", "ocbmd"));
    }

    #[test]
    fn a_relay_copies_every_byte_in_order_and_stops_at_the_end() {
        let (src_r, mut src_w) = cloexec_pipe().unwrap();
        let (mut dst_r, dst_w) = cloexec_pipe().unwrap();
        // A buffer smaller than what is sent, so the copy takes many reads.
        let copier = std::thread::spawn(move || relay(src_r, dst_w, 7));
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        src_w.write_all(&data).unwrap();
        drop(src_w);
        assert_eq!(copier.join().unwrap(), "end of stream");
        let mut got = Vec::new();
        dst_r.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn a_relay_whose_far_side_is_gone_stops_and_says_so() {
        let (src_r, mut src_w) = cloexec_pipe().unwrap();
        let (dst_r, dst_w) = cloexec_pipe().unwrap();
        drop(dst_r);
        src_w.write_all(b"frame").unwrap();
        let why = relay(src_r, dst_w, 64);
        assert!(why.starts_with("write failed"), "{why}");
    }

    /// What the loop can read from `f` (non-blocking) within two seconds, up to `n` bytes.
    fn read_up_to(
        mut f: &File,
        n: usize,
    ) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while got.len() < n && Instant::now() < deadline {
            match f.read(&mut buf) {
                Ok(k) => got.extend_from_slice(&buf[..k]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("{e}"),
            }
        }
        got
    }

    #[test]
    fn the_accessory_relay_carries_both_ways_and_never_blocks_the_loop() {
        // Bench 2026-11-02: the device blocks in read and write, so the loop sat in one of them. A
        // socketpair stands in for it here: it blocks the same way when nobody reads or writes.
        let (dev_side, host) = std::os::unix::net::UnixStream::pair().unwrap();
        let (acc, _watch) = start_acc_relay(File::from(std::os::fd::OwnedFd::from(dev_side))).unwrap();
        let mut buf = [0u8; 64];
        let idle = (&acc.from_host).read(&mut buf).unwrap_err();
        assert_eq!(idle.kind(), std::io::ErrorKind::WouldBlock, "no host bytes: the loop is not held");

        (&host).write_all(b"heartbeat").unwrap();
        assert_eq!(read_up_to(&acc.from_host, 9), b"heartbeat");

        (&acc.to_host).write_all(b"frame").unwrap();
        let mut out = [0u8; 5];
        (&host).read_exact(&mut out).unwrap();
        assert_eq!(&out, b"frame");

        // A host that stops reading: the writer thread blocks on the device, the pipe fills, and the
        // loop's write says WouldBlock instead of waiting with it.
        let chunk = vec![0u8; 64 * 1024];
        let held = (0..512).find_map(|_| match (&acc.to_host).write(&chunk) {
            Ok(_) => None,
            Err(e) => Some(e.kind()),
        });
        assert_eq!(held, Some(std::io::ErrorKind::WouldBlock));
    }

    #[test]
    fn accessory_io_is_the_relay_unless_this_driver_was_found_to_serialize() {
        assert_eq!(AccIo::choose(None, false), AccIo::Relay);
        assert_eq!(AccIo::choose(None, true), AccIo::Direct, "the truck adapter's driver, once found");
        assert_eq!(AccIo::choose(Some("relay"), true), AccIo::Relay, "the bench lever wins");
        assert_eq!(AccIo::choose(Some("direct"), false), AccIo::Direct);
        assert_eq!(AccIo::choose(Some("sideways"), false), AccIo::Relay);
    }

    #[test]
    fn a_task_state_is_read_past_the_command_name() {
        assert_eq!(task_state("4711 (acc-write) D 1 4700 4700 0 -1"), Some('D'));
        assert_eq!(task_state("4711 (odd) name) S 1"), Some('S'), "the name may hold ')'");
        assert_eq!(task_state("garbage"), None);
    }

    #[test]
    fn only_a_first_write_stuck_uninterruptibly_while_the_host_sends_reads_as_a_serializing_driver() {
        // The truck adapter, 2 Nov: no HELLO_ACK ever left, the writer in mutex_lock, HELLOs kept coming.
        assert!(serial_driver(false, SERIAL_BUSY_MS, SERIAL_D_SAMPLES, 2));
        assert!(!serial_driver(true, 60_000, 99, 99), "a write got through: this driver lets the writer in");
        assert!(!serial_driver(false, SERIAL_BUSY_MS - 1, SERIAL_D_SAMPLES, 2), "not yet");
        assert!(!serial_driver(false, 60_000, SERIAL_D_SAMPLES - 1, 9), "asleep interruptibly: waiting on the host");
        assert!(!serial_driver(false, 60_000, 99, 1), "no host sending: nothing to answer");
    }

    #[test]
    fn single_threaded_io_hands_the_loop_the_device_itself() {
        let (dev_side, host) = std::os::unix::net::UnixStream::pair().unwrap();
        let (acc, watch) = start_acc_io(File::from(std::os::fd::OwnedFd::from(dev_side)), AccIo::Direct).unwrap();
        assert!(watch.is_none(), "no relay, nothing to watch");
        let mut buf = [0u8; 64];
        let idle = (&acc.from_host).read(&mut buf).unwrap_err();
        assert_eq!(idle.kind(), std::io::ErrorKind::WouldBlock);
        (&host).write_all(b"hello").unwrap();
        assert_eq!(read_up_to(&acc.from_host, 5), b"hello");
        (&acc.to_host).write_all(b"ack").unwrap();
        let mut out = [0u8; 3];
        (&host).read_exact(&mut out).unwrap();
        assert_eq!(&out, b"ack");
    }

    #[test]
    fn the_relay_writer_reports_reads_and_a_write_that_got_through() {
        let (dev_side, host) = std::os::unix::net::UnixStream::pair().unwrap();
        let (acc, watch) = start_acc_relay(File::from(std::os::fd::OwnedFd::from(dev_side))).unwrap();
        (&host).write_all(b"hello").unwrap();
        assert_eq!(read_up_to(&acc.from_host, 5), b"hello");
        assert!(watch.reads.load(Ordering::Acquire) >= 1);
        (&acc.to_host).write_all(b"ack").unwrap();
        let mut out = [0u8; 3];
        (&host).read_exact(&mut out).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !watch.wrote.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(watch.wrote.load(Ordering::Acquire));
        assert_eq!(watch.busy_since.load(Ordering::Acquire), 0, "no write under way");
        let mut check = SerialCheck::new(watch);
        assert!(!check.tick(mono_ms() + 60_000), "a driver that let a write through is never flagged");
    }

    #[test]
    fn a_host_is_heard_at_its_hello_and_answered_at_its_next_frame() {
        let _files = host_frame_files_lock();
        let _ = std::fs::remove_file(HEARD_FILE);
        let _ = std::fs::remove_file(ANSWERED_FILE);
        let mut d = td();
        (d.heard, d.answered) = host_frames_on_record();
        assert!(!d.heard && !d.answered, "a fresh boot has nothing on record");
        d.note_host_frame(false);
        assert!(!d.answered, "nothing before a HELLO counts");
        d.note_host_frame(true);
        d.note_host_frame(true);
        assert!(d.heard && !d.answered, "HELLOs alone: the host has not had our HELLO_ACK");
        assert!(std::path::Path::new(HEARD_FILE).exists() && !std::path::Path::new(ANSWERED_FILE).exists());
        d.note_host_frame(false);
        assert!(d.answered && std::path::Path::new(ANSWERED_FILE).exists());
        let _ = std::fs::remove_file(HEARD_FILE);
        let _ = std::fs::remove_file(ANSWERED_FILE);
    }

    #[test]
    fn a_restarted_ocbmd_takes_the_hosts_next_frame_as_the_answer_to_the_hello_before_it() {
        // The truck adapter, 2 Nov 21:06: the ocbmd that heard the HELLO restarted for single-threaded
        // I/O, and the host's SUBSCRIBE came to the next one.
        let _files = host_frame_files_lock();
        std::fs::write(HEARD_FILE, "40\n").unwrap();
        let _ = std::fs::remove_file(ANSWERED_FILE);
        let mut d = td();
        (d.heard, d.answered) = host_frames_on_record();
        assert!(d.heard && !d.answered);
        d.note_host_frame(true);
        assert_eq!(
            std::fs::read_to_string(HEARD_FILE).unwrap(),
            "40\n",
            "a HELLO to the restarted ocbmd keeps the first one's time"
        );
        assert!(!std::path::Path::new(ANSWERED_FILE).exists());
        d.note_host_frame(false);
        assert!(std::path::Path::new(ANSWERED_FILE).exists(), "the first non-HELLO frame is the answer");
        let _ = std::fs::remove_file(HEARD_FILE);
        let _ = std::fs::remove_file(ANSWERED_FILE);
    }

    // ---- the Wi-Fi link: one host at a time, and its set-up (wifi.rs) -------------------------------------------

    /// A daemon in Wi-Fi mode with nobody holding the box: its output a sink, USB's kept aside.
    fn td_wifi() -> Daemon {
        let mut d = td();
        d.wifi.on = true;
        d.wifi.usb_out = Some(OpenOptions::new().write(true).open("/dev/null").unwrap());
        d
    }

    /// What has reached a transport's output pipe, as frames.
    fn frames_out(f: &mut File) -> Vec<(u16, u8, Vec<u8>)> {
        let mut raw = Vec::new();
        let mut b = [0u8; 4096];
        while let Ok(n) = f.read(&mut b) {
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&b[..n]);
        }
        let mut r = p::Reassembler::new();
        r.push(&raw);
        let mut out = vec![0u8; p::MAX_PAYLOAD];
        let mut v = Vec::new();
        while let Some((ch, fl, n)) = r.next(&mut out) {
            v.push((ch, fl, out[..n].to_vec()));
        }
        v
    }

    #[test]
    fn hello_ack_offers_the_wifi_link_capability() {
        let mut d = td();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x1111_0001, b""));
        let ack = sent(&mut d).into_iter().find(|(_, _, pl)| pl.first() == Some(&p::CT_HELLO_ACK)).unwrap();
        let caps = u32::from_le_bytes([ack.2[2], ack.2[3], ack.2[4], ack.2[5]]);
        assert_ne!(caps & p::CAP_WIFI_LINK, 0);
        assert_ne!(caps & p::CAP_WIFI_SCAN, 0, "MGMT_WIFI_SCAN (30 Nov 2026)");
    }

    /// MGMT_WIFI_SCAN through the daemon (scan.rs), its entry (wifi_sta.sh `scan`) stood in for by a script at the test
    /// path that prints what the real one would: every reply at once or from the tick, with the pipe read as the loop
    /// reads it. LAST with nothing known; FRESH answered SCANNING, its list then LAST's (and a FRESH within 10 s answered
    /// with it, no new run); a busy and a failed FRESH (the list before kept); a malformed request; no name in a log.
    #[test]
    fn mgmt_wifi_scan_answers_at_once_and_its_fresh_scan_is_read_back_with_last() {
        let _l = wifi_file_lock();
        let entry = |out: &str| {
            std::fs::write(scan::KEEPER, format!("printf '{out}'\necho \"$@\" > {}.args\n", scan::KEEPER)).unwrap();
        };
        let replies = |d: &mut Daemon| -> Vec<Vec<u8>> {
            sent_lo(d).into_iter().filter(|(ch, _, pl)| *ch == p::CH_MGMT && pl[..2] == [p::MGMT_ACK, p::MGMT_WIFI_SCAN]).map(|f| f.2).collect()
        };
        // Ticks until the run is over (a test's child: a shell printing a few bytes).
        let settle = |d: &mut Daemon| {
            for _ in 0..250 {
                std::thread::sleep(Duration::from_millis(20));
                d.presence_tick(Instant::now());
                if !d.scan.busy() {
                    return;
                }
            }
            panic!("the entry never ended");
        };
        let mut d = td();
        let none = vec![p::MGMT_ACK, p::MGMT_WIFI_SCAN, p::WIFI_SCAN_OK, 0xff, 0xff, 0];
        entry("none\\n");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_LAST]);
        assert!(replies(&mut d).is_empty(), "a LAST asks the station first (the entry), answered from the tick");
        settle(&mut d);
        assert_eq!(replies(&mut d), vec![none.clone()], "nothing known: status 0, age 0xFFFF, no entry");
        assert_eq!(std::fs::read_to_string(format!("{}.args", scan::KEEPER)).unwrap().trim(), "scan last");
        // FRESH: SCANNING at once; the entry's list (2 entries, 3 s old), then LAST's.
        let (_, list) = scan::encode(
            vec![scan::Seen { name: b"Example Net".to_vec(), freq: 2437, level: -40, sec: p::WIFI_SEC_PSK, age: 3 }],
            None,
        );
        let printf: String = [&b"L\x03\x00"[..], &list].concat().iter().map(|b| format!("\\{b:03o}")).collect();
        entry(&printf);
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FRESH]);
        let scanning = vec![p::MGMT_ACK, p::MGMT_WIFI_SCAN, p::WIFI_SCAN_SCANNING, 0xff, 0xff, 0];
        assert_eq!(replies(&mut d), vec![scanning], "FRESH answers SCANNING at once");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_LAST]);
        assert_eq!(replies(&mut d)[0][2], p::WIFI_SCAN_SCANNING, "a LAST meanwhile: SCANNING, no read of its own");
        settle(&mut d);
        assert_eq!(std::fs::read_to_string(format!("{}.args", scan::KEEPER)).unwrap().trim(), "scan fresh");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_LAST]);
        let got = replies(&mut d);
        assert_eq!(got.len(), 1, "the list is under a minute old: LAST answers it at once");
        assert_eq!((got[0][2], got[0][5..].to_vec()), (p::WIFI_SCAN_OK, list.clone()));
        assert!((3..=5).contains(&u16::from_le_bytes([got[0][3], got[0][4]])), "its age, from the entry's 3 s");
        // Within 10 s of that scan's end a FRESH starts nothing and answers its list.
        entry("busy\\n");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FRESH]);
        assert!(!d.scan.busy() && replies(&mut d)[0][2] == p::WIFI_SCAN_OK, "no new run under 10 s");
        // Busy, the no-link CarPlay AP (busy_ap), failed (no output at all) and no station: the FRESH's status, read
        // with LAST (a fresh state each, past the 10 s).
        for (out, want) in [
            ("busy\\n", p::WIFI_SCAN_BUSY),
            ("busy_ap\\n", p::WIFI_SCAN_BUSY_AP),
            ("", p::WIFI_SCAN_FAILED),
            ("none\\n", p::WIFI_SCAN_NO_RADIO),
        ] {
            d.scan = scan::Scan::default();
            entry(out);
            d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FRESH]);
            settle(&mut d);
            entry("none\\n");
            d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_LAST]);
            settle(&mut d);
            let got = replies(&mut d);
            assert_eq!(got.len(), 2, "{out:?}: SCANNING, then LAST's");
            assert_eq!(got[1], [&[p::MGMT_ACK, p::MGMT_WIFI_SCAN, want][..], &[0xff, 0xff, 0]].concat(), "{out:?}");
        }
        for bad in [&[p::MGMT_WIFI_SCAN][..], &[p::MGMT_WIFI_SCAN, 3], &[p::MGMT_WIFI_SCAN, 0, 0], &[p::MGMT_WIFI_SCAN, 2, 0]] {
            d.handle_mgmt(bad);
            assert_eq!(replies(&mut d), vec![vec![p::MGMT_ACK, p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FAILED, 0xff, 0xff, 0]]);
        }
        let _ = std::fs::remove_file(scan::KEEPER);
        let _ = std::fs::remove_file(format!("{}.args", scan::KEEPER));
    }

    /// MGMT_WIFI_SCAN FORCE (the owner's "Option B", 30 Nov 2026) through the daemon, its entry stood in for as above:
    /// FRESH's replies (SCANNING at once, the outcome with LAST, a list under 10 s old answered with no new run: no second
    /// restart); the entry asked `scan force`, or `scan force call` while the head unit's microphone stream to the phone
    /// is open (carplayd's `uplink on`: a call, or Siri), whose busy is LAST's 1. A FRESH there still runs `scan fresh`.
    #[test]
    fn mgmt_wifi_scan_force_is_fresh_with_its_own_word_and_the_microphone_said() {
        let _l = wifi_file_lock();
        let entry = |out: &str| {
            std::fs::write(scan::KEEPER, format!("printf '{out}'\necho \"$@\" > {}.args\n", scan::KEEPER)).unwrap();
        };
        let args = || std::fs::read_to_string(format!("{}.args", scan::KEEPER)).unwrap().trim().to_string();
        let replies = |d: &mut Daemon| -> Vec<Vec<u8>> {
            sent_lo(d).into_iter().filter(|(ch, _, pl)| *ch == p::CH_MGMT && pl[..2] == [p::MGMT_ACK, p::MGMT_WIFI_SCAN]).map(|f| f.2).collect()
        };
        let settle = |d: &mut Daemon| {
            for _ in 0..250 {
                std::thread::sleep(Duration::from_millis(20));
                d.presence_tick(Instant::now());
                if !d.scan.busy() {
                    return;
                }
            }
            panic!("the entry never ended");
        };
        let last = |d: &mut Daemon| {
            entry("none\\n");
            d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_LAST]);
            settle(d);
            replies(d).pop().unwrap()
        };
        let scanning = vec![p::MGMT_ACK, p::MGMT_WIFI_SCAN, p::WIFI_SCAN_SCANNING, 0xff, 0xff, 0];
        let mut d = td();
        // A FRESH in the BUSY_AP state: SCANNING, then 5 with LAST; FORCE is never implied.
        entry("busy_ap\\n");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FRESH]);
        assert_eq!(replies(&mut d), vec![scanning.clone()]);
        settle(&mut d);
        assert_eq!(args(), "scan fresh");
        assert_eq!(last(&mut d), [p::MGMT_ACK, p::MGMT_WIFI_SCAN, p::WIFI_SCAN_BUSY_AP, 0xff, 0xff, 0]);
        // FORCE: SCANNING at once, `scan force`, its list then LAST's.
        let (_, list) = scan::encode(
            vec![scan::Seen { name: b"Example Net".to_vec(), freq: 5180, level: -52, sec: p::WIFI_SEC_PSK, age: 2 }],
            None,
        );
        let printf: String = [&b"L\x02\x00"[..], &list].concat().iter().map(|b| format!("\\{b:03o}")).collect();
        entry(&printf);
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FORCE]);
        assert_eq!(replies(&mut d), vec![scanning.clone()], "FORCE answers SCANNING at once, as FRESH");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FORCE]);
        assert_eq!(replies(&mut d), vec![scanning.clone()], "a FORCE while it scans: SCANNING, never a second run");
        settle(&mut d);
        assert_eq!(args(), "scan force");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_LAST]);
        let got = replies(&mut d);
        assert_eq!((got[0][2], got[0][5..].to_vec()), (p::WIFI_SCAN_OK, list.clone()), "its list, LAST's at once");
        // Within 10 s of that scan's end a FORCE starts nothing (no second restart) and answers its list.
        entry("busy\\n");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FORCE]);
        assert!(!d.scan.busy() && replies(&mut d)[0][2] == p::WIFI_SCAN_OK, "no new run under 10 s");
        // The microphone stream to the phone open (a call or Siri): `scan force call`; the entry's busy is LAST's 1.
        d.scan = scan::Scan::default();
        d.on_mic_backchannel_line("uplink on 16000 1");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FORCE]);
        settle(&mut d);
        assert_eq!(args(), "scan force call");
        assert_eq!(last(&mut d)[2], p::WIFI_SCAN_BUSY, "a call: BUSY, nothing restarted");
        entry("busy_ap\\n");
        d.scan = scan::Scan::default();
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FRESH]);
        settle(&mut d);
        assert_eq!(args(), "scan fresh", "a FRESH is told nothing of the call");
        // The stream closed: `scan force` again.
        d.on_mic_backchannel_line("uplink off");
        d.scan = scan::Scan::default();
        entry("busy\\n");
        d.handle_mgmt(&[p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FORCE]);
        settle(&mut d);
        assert_eq!(args(), "scan force");
        let _ = std::fs::remove_file(scan::KEEPER);
        let _ = std::fs::remove_file(format!("{}.args", scan::KEEPER));
    }

    #[test]
    fn a_wifi_hosts_hello_takes_a_free_box_and_its_answer_goes_over_its_link() {
        let mut d = td_wifi();
        let (link, mut out, _host) = wifi::test_link(7);
        d.wifi.links.push(link);
        let t = Instant::now();
        let hello7 = hello(0x0700_0007, b"");
        assert_eq!(d.admit(Via::Wifi(7), p::CH_CTRL, &hello7, t), Admit::Take);
        assert_eq!(d.wifi.via, Some(Via::Wifi(7)));
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello7);
        d.drain();
        let got = frames_out(&mut out);
        assert!(got.iter().any(|(ch, _, pl)| *ch == p::CH_CTRL && pl.first() == Some(&p::CT_HELLO_ACK)), "{got:?}");
    }

    #[test]
    fn a_wifi_links_first_frame_must_be_its_hello() {
        let mut d = td_wifi();
        let (link, _out, _host) = wifi::test_link(3);
        d.wifi.links.push(link);
        assert!(matches!(d.admit(Via::Wifi(3), p::CH_CTRL, &[p::CT_HEARTBEAT], Instant::now()), Admit::Refuse(_)));
        assert_eq!(d.wifi.via, None);
    }

    #[test]
    fn a_wifi_holder_keeps_the_box_from_wifi_hosts_until_it_goes_quiet_but_usb_always_takes_it() {
        let mut d = td_wifi();
        let (l1, _o1, _h1) = wifi::test_link(1);
        let (l2, _o2, mut h2) = wifi::test_link(2);
        d.wifi.links.push(l1);
        d.wifi.links.push(l2);
        let t = Instant::now();
        // USB speaks first: it takes the free box (any frame, as in 2.7.1).
        assert_eq!(d.admit(Via::Usb, p::CH_CTRL, &hello(0xAAAA_0001, b""), t), Admit::Take);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0xAAAA_0001, b""));
        assert_eq!(d.wifi.via, Some(Via::Usb));
        // A host over Wi-Fi is refused while USB has spoken within the hold, even one with USB's own instance nonce
        // (the same-host move is gone: the listener closes it before its hello anyway, notes/ocbm.md).
        let t5 = t + Duration::from_secs(5);
        assert!(matches!(d.admit(Via::Wifi(1), p::CH_CTRL, &hello(0xBBBB_0002, b""), t5), Admit::Refuse(_)));
        assert!(matches!(d.admit(Via::Wifi(1), p::CH_CTRL, &hello(0xAAAA_0001, b""), t5), Admit::Refuse(_)));
        assert_eq!(d.wifi.via, Some(Via::Usb));
        // USB quiet for HOLD_SILENCE: a Wi-Fi host's HELLO takes the box.
        let late = t5 + wifi::HOLD_SILENCE;
        assert_eq!(d.admit(Via::Wifi(2), p::CH_CTRL, &hello(0xCCCC_0003, b""), late), Admit::Take);
        assert_eq!(d.wifi.via, Some(Via::Wifi(2)));
        assert!(d.wifi.usb_out.is_some(), "USB's output kept aside");
        // Another Wi-Fi host is refused while that one is fresh; USB is never: it takes the box at once, and the Wi-Fi
        // holder's link closes.
        assert!(matches!(d.admit(Via::Wifi(1), p::CH_CTRL, &hello(0xDDDD_0004, b""), late), Admit::Refuse(_)));
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], late);
        assert_eq!(d.wifi.via, Some(Via::Usb), "physical presence beats radio");
        assert!(closed(&mut h2), "the Wi-Fi holder's link closed");
    }

    /// A USB host's frames are never dropped for the set-up window or a set-up link: its first frame ends the window
    /// (even while it waits to be offered) and every set-up link, and is handled itself.
    #[test]
    fn a_usb_frame_ends_the_set_up_window_and_its_links_and_is_taken() {
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (mut out, mut host) = setup_link_on(&mut d, 1 << 39);
        assert!(d.link_frame(0, p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x5e70_0002, b""), Instant::now()));
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0123_4567, b""), Instant::now());
        assert_eq!(d.setup.phase, setup::Phase::Over);
        assert!(closed(&mut host), "the set-up link ended");
        assert!(sent(&mut d).iter().any(|(_, _, pl)| pl.first() == Some(&p::CT_HELLO_ACK)), "USB's HELLO answered");
        assert_eq!(d.host_instance, Some(0x0123_4567));
        assert!(frames_out(&mut out).iter().all(|(_, _, pl)| pl.first() == Some(&p::CT_HELLO_ACK)), "only the set-up HELLO's answer went there");
        let mut d = td();
        d.setup.phase = setup::Phase::Waiting(Instant::now());
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], Instant::now());
        assert_eq!(d.setup.phase, setup::Phase::Over, "never offered after a USB host spoke");
    }

    #[test]
    fn ct_stop_lets_the_box_go_and_the_output_goes_to_the_sink() {
        let mut d = td_wifi();
        let (l, _o, _h) = wifi::test_link(4);
        d.wifi.links.push(l);
        let t = Instant::now();
        assert_eq!(d.admit(Via::Wifi(4), p::CH_CTRL, &hello(0x0400_0004, b""), t), Admit::Take);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0400_0004, b""));
        assert_eq!(d.admit(Via::Wifi(4), p::CH_CTRL, &[p::CT_STOP], t), Admit::Take);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert_eq!(d.wifi.via, None, "a host that stopped holds nothing");
        // USB now takes the box with its first frame.
        assert_eq!(d.admit(Via::Usb, p::CH_CTRL, &[p::CT_HEARTBEAT], t), Admit::Take);
        assert_eq!(d.wifi.via, Some(Via::Usb));
    }

    #[test]
    fn a_lost_link_frees_the_box_for_the_next_host() {
        let mut d = td_wifi();
        let (l, _o, _h) = wifi::test_link(5);
        d.wifi.links.push(l);
        let t = Instant::now();
        assert_eq!(d.admit(Via::Wifi(5), p::CH_CTRL, &hello(0x0500_0005, b""), t), Admit::Take);
        d.link_lost(0);
        assert_eq!(d.wifi.via, None);
        assert!(d.wifi.links.is_empty());
        assert_eq!(d.admit(Via::Usb, p::CH_CTRL, &[p::CT_HEARTBEAT], t), Admit::Take);
    }

    /// The tests that write wifi::LINK_FILE, one at a time.
    fn wifi_file_lock() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// MGMT_WIFI_LINK v2 (mode `ap`): `[0E][02][key 32][band]`.
    fn v2(key: u8, band: u8) -> Vec<u8> {
        [&[p::MGMT_WIFI_LINK, 2][..], &[key; 32], &[band]].concat()
    }

    /// MGMT_WIFI_LINK v1, the hotspot form: `[0E][01][key 32][ssid_len][ssid][psk_len][psk]`.
    fn v1(key: u8, ssid: &str, psk: &str) -> Vec<u8> {
        let mut b = vec![p::MGMT_WIFI_LINK, 1];
        b.extend_from_slice(&[key; 32]);
        b.push(ssid.len() as u8);
        b.extend_from_slice(ssid.as_bytes());
        b.push(psk.len() as u8);
        b.extend_from_slice(psk.as_bytes());
        b
    }

    /// The AP a v2's ACK names, under wifi::AP_ROOT (held under wifi_file_lock): CarLink-0000, example-pass.
    fn ap_named() {
        let root = wifi::AP_ROOT;
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(format!("{root}/etc/ocbm")).unwrap();
        std::fs::write(format!("{root}/etc/carplay_ident"), "CarLink-0000\n").unwrap();
        std::fs::write(format!("{root}/etc/hostapd.conf"), "ssid=CarLink-0000\nwpa_passphrase=example-pass\nchannel=36\n").unwrap();
    }

    fn mgmt_acks(d: &mut Daemon) -> Vec<(u8, u8)> {
        sent_lo(d).into_iter().filter(|(ch, _, pl)| *ch == p::CH_MGMT && pl.first() == Some(&p::MGMT_ACK)).map(|(_, _, pl)| (pl[1], pl[2])).collect()
    }

    #[test]
    fn mgmt_wifi_link_is_stored_acked_then_applied_and_a_bad_body_changes_nothing() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        let mut d = td();
        d.handle_mgmt(&[p::MGMT_WIFI_LINK, 2, 0]);
        assert_eq!(mgmt_acks(&mut d), vec![(p::MGMT_WIFI_LINK, 1)]);
        assert!(!std::path::Path::new(wifi::LINK_FILE).exists(), "a refused body writes nothing");
        assert!(d.wifi.pending.is_none());

        d.handle_mgmt(&v1(0x21, "Example Hotspot", &"ab".repeat(32)));
        assert_eq!(mgmt_acks(&mut d), vec![(p::MGMT_WIFI_LINK, 0)]);
        let c = wifi::read_link_conf(wifi::LINK_FILE).expect("stored");
        assert_eq!((c.key.0, c.ssid.as_str(), c.ap), ([0x21; 32], "Example Hotspot", None));
        let (at, came, before) = d.wifi.pending.clone().expect("an apply pending");
        assert_eq!((came, before), (Some(Via::Usb), None), "set up over USB, nothing before");
        // Not before its time: the ACK goes first.
        d.wifi_tick(at - Duration::from_millis(100), false);
        assert!(d.wifi.pending.is_some() && !d.wifi.on);
        // Clear: stored at once, applied after.
        d.handle_mgmt(&[p::MGMT_WIFI_LINK]);
        assert_eq!(mgmt_acks(&mut d), vec![(p::MGMT_WIFI_LINK, 0)]);
        assert!(!std::path::Path::new(wifi::LINK_FILE).exists());
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// The hotspot mode again (round 3, 28 Nov 2026): the contract's pinned v1 vectors (notes/ocbm.md, fake values) are
    /// taken, their ACK round 1's three bytes `820e00` (no tail), the hotspot mode stored and applied (the listener on
    /// the station's network, MGMT_INFO round 1's object); a malformed v1 is status 1 and changes nothing. Status 2 is
    /// never sent.
    #[test]
    fn a_v1_is_the_hotspot_mode_acked_as_in_round_1() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        let acks = |d: &mut Daemon| -> Vec<String> {
            sent_lo(d).into_iter().filter(|(ch, _, pl)| *ch == p::CH_MGMT && pl.first() == Some(&p::MGMT_ACK)).map(|(_, _, pl)| ocbm_link::hex(&pl)).collect()
        };
        let unhex = |s: &str| -> Vec<u8> { (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect() };
        let hotspot = unhex(&format!("0e01{}0f6578616d706c652d686f7473706f7440{}", "11".repeat(32), "30313233343536373839616263646566".repeat(4)));
        let mut d = td();
        d.handle_mgmt(&hotspot);
        assert_eq!(acks(&mut d), vec!["820e00".to_string()], "the 115 B vector: status 0, no tail");
        let c = wifi::read_link_conf(wifi::LINK_FILE).expect("stored");
        assert_eq!((c.key.0, c.ssid.as_str(), c.psk.as_str(), c.ap), ([0x11; 32], "example-hotspot", "0123456789abcdef".repeat(4).as_str(), None));
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        let ap_flag = |d: &Daemon| d.wifi.shared.as_ref().map(|s| s.ap.load(std::sync::atomic::Ordering::Acquire));
        assert!(d.wifi.on && ap_flag(&d) == Some(false) && !d.wifi.apk.restart, "listening on the station's network; no AP kept");
        assert_eq!(d.wifi.info(), format!("{{\"mode\":\"hotspot\",\"state\":\"joining\",\"channel\":0,\"ap_channel\":{},\"usb_only\":false}}", wifi::ap_channel(&wifi::ap_conf_text(wifi::AP_SESSION_CONF, wifi::HOSTAPD_CONF))));
        d.handle_mgmt(&unhex(&format!("0e01{}0000", "11".repeat(32))));
        assert_eq!(acks(&mut d), vec!["820e00".to_string()], "the 36 B key-only vector: status 0");
        let c = wifi::read_link_conf(wifi::LINK_FILE).expect("stored");
        assert_eq!((c.ssid.as_str(), c.ap), ("", None), "the key alone: the hotspot mode with no hotspot");
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        assert!(d.wifi.info().starts_with("{\"mode\":\"hotspot\",\"state\":"), "{}", d.wifi.info());
        let before = std::fs::read(wifi::LINK_FILE).unwrap();
        for bad in [v1(0x62, "net", "short"), v1(0x62, "", &"ab".repeat(32)), vec![p::MGMT_WIFI_LINK, 1]] {
            d.handle_mgmt(&bad);
            assert_eq!(acks(&mut d), vec!["820e01".to_string()], "{} B: refused, status 1", bad.len());
            assert!(d.wifi.pending.is_none());
        }
        assert_eq!(std::fs::read(wifi::LINK_FILE).unwrap(), before, "the link as it was");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// The keeper watch (30 Nov 2026: a restart's keeper had left as "already running", and no keeper ran with the new
    /// hotspot stored until the next boot): ocbmd, on its pass's tick, starts a keeper when none runs and a hotspot is
    /// stored, at its first look KEEPER_FIRST on, never before; one running is left alone. The keeper's own script, in a
    /// scratch root.
    #[test]
    fn the_daemon_starts_a_station_keeper_when_none_runs_with_a_hotspot_stored() {
        let wait = |cond: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end && !cond() {
                std::thread::sleep(Duration::from_millis(50));
            }
            cond()
        };
        let mut d = td();
        let k = wifi::keeper_scratch("watch", "Example Hotspot", "0.2");
        d.wifi.keeper = k.clone();
        d.wifi.conf = Some(wifi::LinkConf::on_hotspot(ocbm_link::LinkKey([0x4b; 32]), "Example Hotspot", &"cd".repeat(32)));
        let log = || std::fs::read_to_string(&k.log).unwrap_or_default();
        let t0 = Instant::now();
        d.keeper_tick(t0);
        d.keeper_tick(t0 + wifi::KEEPER_FIRST - Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(300));
        assert!(wifi::keepers_running(&k).is_empty() && wifi::keeper_at(&k) == wifi::Keeper::None, "no look before KEEPER_FIRST");
        d.keeper_tick(t0 + wifi::KEEPER_FIRST);
        assert!(wait(&|| matches!(wifi::keeper_at(&k), wifi::Keeper::Running(_))), "started at the first look:\n{}", log());
        d.keeper_tick(t0 + wifi::KEEPER_FIRST + wifi::KEEPER_LOOK * 3);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(wifi::keepers_running(&k).len(), 1, "one running: none more started");
        assert_eq!(log().matches("keeping the station on the hotspot").count(), 1, "{}", log());
        // Mode ap set up (no hotspot): its restart stops the keeper, and the watch starts none.
        wifi::keeper_scratch_link(&k, "");
        wifi::keeper_restart_now(&k);
        d.wifi.conf = Some(wifi::LinkConf::on_ap(ocbm_link::LinkKey([0x4b; 32]), wifi::Band::G24, None));
        d.keeper_tick(t0 + wifi::KEEPER_FIRST * 9);
        std::thread::sleep(Duration::from_millis(500));
        assert!(wifi::keepers_running(&k).is_empty() && wifi::keeper_at(&k) == wifi::Keeper::None, "mode ap: no keeper\n{}", log());
        wifi::keeper_scratch_end(&k);
    }

    /// The hotspot mode's fallback (2 Dec 2026, btd's link_fallback.rs): with the link given up for this boot the
    /// daemon's watch starts no keeper (said once); a host's CT_STOP asks for the link again: the flag goes and a keeper
    /// starts. The keeper's own script, in a scratch root.
    #[test]
    fn no_keeper_while_the_link_is_given_up_and_a_hosts_ct_stop_asks_for_it_again() {
        let wait = |cond: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end && !cond() {
                std::thread::sleep(Duration::from_millis(50));
            }
            cond()
        };
        let mut d = td();
        let k = wifi::keeper_scratch("parked", "Example Hotspot", "0.2");
        d.wifi.keeper = k.clone();
        d.wifi.conf = Some(wifi::LinkConf::on_hotspot(ocbm_link::LinkKey([0x4b; 32]), "Example Hotspot", &"cd".repeat(32)));
        let log = || std::fs::read_to_string(&k.log).unwrap_or_default();
        std::fs::write(&k.fallback, "channel=6 after=35\n").unwrap();
        let t0 = Instant::now();
        d.keeper_tick(t0);
        d.keeper_tick(t0 + wifi::KEEPER_FIRST);
        assert!(d.wifi.kw.parked, "the first look: parked");
        d.keeper_tick(t0 + wifi::KEEPER_FIRST + wifi::KEEPER_LOOK);
        std::thread::sleep(Duration::from_millis(500));
        assert!(wifi::keepers_running(&k).is_empty() && wifi::keeper_at(&k) == wifi::Keeper::None, "no keeper\n{}", log());
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(!wifi::fallback_on(&k), "a host's CT_STOP removes the flag");
        assert!(wait(&|| matches!(wifi::keeper_at(&k), wifi::Keeper::Running(_))), "a keeper again:\n{}", log());
        d.keeper_tick(t0 + wifi::KEEPER_FIRST + wifi::KEEPER_LOOK * 2);
        assert!(!d.wifi.kw.parked, "the watch as before");
        wifi::keeper_scratch_end(&k);
    }

    /// btd's fallback flag in the scratch adapter `k`, written `ago` before now (its mtime: the flag's time).
    fn give_up_ago(k: &wifi::KeeperAt, ago: Duration) {
        std::fs::write(&k.fallback, "channel=6 after=35\n").unwrap();
        let f = std::fs::File::options().write(true).open(&k.fallback).unwrap();
        f.set_modified(std::time::SystemTime::now() - ago).unwrap();
    }

    /// A scratch adapter in the hotspot mode for the fallback's lapse, this start of ocbmd beginning at `t0`.
    fn lapse_scratch(name: &str, t0: Instant) -> (Daemon, wifi::KeeperAt) {
        let mut d = td();
        let k = wifi::keeper_scratch(name, "Example Hotspot", "0.2");
        d.wifi.keeper = k.clone();
        let key = ocbm_link::LinkKey([0x4b; 32]);
        d.wifi.conf = Some(wifi::LinkConf::on_hotspot(key, "Example Hotspot", &"cd".repeat(32)));
        d.wifi.started = t0;
        (d, k)
    }

    /// The fallback's lapse (3 Dec 2026): btd's flag stands 60 s from its time with no host attached on any transport,
    /// and ocbmd ends it as a host's CT_STOP would (the flag gone, a keeper started), marked lapsed first. The Carlink
    /// with no USB bridge, subscribed over the hotspot link from before the flag (the link the fallback cut, its
    /// subscription lingering until the heartbeat watchdog), holds nothing. A host's CT_STOP after leaves the marker.
    #[test]
    fn the_links_fallback_lapses_60_s_from_its_flag_with_no_host() {
        let _flag = presence_flag_lock();
        let wait = |cond: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end && !cond() {
                std::thread::sleep(Duration::from_millis(50));
            }
            cond()
        };
        let t0 = Instant::now();
        let (mut d, k) = lapse_scratch("lapse", t0);
        let lapsed = || std::path::Path::new(&k.lapsed).exists();
        d.wifi.on = true;
        d.wifi.via = Some(wifi::Via::Wifi(1));
        d.subscribed = true;
        give_up_ago(&k, Duration::from_secs(20));
        d.keeper_tick(t0);
        d.keeper_tick(t0 + wifi::KEEPER_FIRST);
        assert!(d.wifi.kw.parked && wifi::fallback_on(&k), "the first look, 20 s from the flag's time: parked");
        for s in [40, 50, 60, 69] {
            d.keeper_tick(t0 + Duration::from_secs(s));
        }
        assert!(wifi::fallback_on(&k) && !lapsed(), "59 s from the flag's time: it stands");
        assert!(wifi::keepers_running(&k).is_empty(), "and no keeper");
        d.keeper_tick(t0 + Duration::from_secs(70));
        assert!(!wifi::fallback_on(&k) && lapsed(), "60 s from the flag's time: lapsed, marked, the flag gone");
        assert!(wait(&|| matches!(wifi::keeper_at(&k), wifi::Keeper::Running(_))), "a keeper: back to the hotspot");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(lapsed(), "a host's CT_STOP leaves the marker: btd gives the link up no more this boot");
        wifi::keeper_scratch_end(&k);
    }

    /// ...but a host that attaches while the flag stands holds it, and the fallback stays as before (until a host's
    /// CT_STOP, a new set-up or a reboot): its CT_SUBSCRIBE over USB (the bridge's case; its heartbeat lost after) or
    /// over Wi-Fi, or one subscribed over USB at a look.
    #[test]
    fn a_host_attached_while_the_links_fallback_stands_holds_it() {
        let _flag = presence_flag_lock();
        for how in ["usb_subscribe", "usb_at_a_look", "wifi_subscribe"] {
            let t0 = Instant::now();
            let (mut d, k) = lapse_scratch(how, t0);
            give_up_ago(&k, Duration::from_secs(20));
            d.keeper_tick(t0);
            d.keeper_tick(t0 + wifi::KEEPER_FIRST);
            match how {
                "usb_subscribe" => {
                    d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE]);
                    d.subscribed = false;
                }
                "usb_at_a_look" => d.subscribed = true,
                _ => {
                    d.wifi.on = true;
                    d.wifi.via = Some(wifi::Via::Wifi(1));
                    d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_SUBSCRIBE]);
                    d.subscribed = false;
                }
            }
            for s in (40..=400).step_by(5) {
                d.keeper_tick(t0 + Duration::from_secs(s));
            }
            assert!(wifi::fallback_on(&k) && !std::path::Path::new(&k.lapsed).exists(), "{how}: the fallback stays");
            wifi::keeper_scratch_end(&k);
        }
    }

    /// No flag: nothing of a lapse (no marker), the keeper watch as before. A flag older than this start of ocbmd (it
    /// restarted while the fallback stood): this start saw only part of the window, and a host may have attached before
    /// it, so no lapse; the same flag with this ocbmd running all along: the lapse at its first look. A marker that
    /// cannot be written: the fallback stays, tried once.
    #[test]
    fn no_lapse_with_no_flag_nor_for_a_flag_older_than_this_ocbmd() {
        let t0 = Instant::now();
        let (mut d, k) = lapse_scratch("noflag", t0);
        for s in (0..=400).step_by(5) {
            d.keeper_tick(t0 + Duration::from_secs(s));
        }
        assert!(!d.wifi.kw.parked && !std::path::Path::new(&k.lapsed).exists(), "no flag: no lapse, no marker");
        wifi::keeper_scratch_end(&k);
        for (up, lapses) in [(wifi::KEEPER_FIRST, false), (Duration::from_secs(600), true)] {
            let (mut d, k) = lapse_scratch(&format!("old{}", up.as_secs()), t0);
            give_up_ago(&k, Duration::from_secs(120));
            d.keeper_tick(t0 + up - wifi::KEEPER_FIRST);
            d.keeper_tick(t0 + up);
            for s in 1..=12 {
                d.keeper_tick(t0 + up + wifi::KEEPER_LOOK * s);
            }
            assert_eq!(!wifi::fallback_on(&k), lapses, "a flag 120 s old, ocbmd {} s: lapses {lapses}", up.as_secs());
            assert_eq!(std::path::Path::new(&k.lapsed).exists(), lapses);
            wifi::keeper_scratch_end(&k);
        }
        let (mut d, mut k) = lapse_scratch("nomark", t0);
        k.lapsed = format!("{}/no_such_dir/wifi_link_fallback_lapsed", k.proc_dir);
        d.wifi.keeper = k.clone();
        give_up_ago(&k, Duration::from_secs(120));
        d.keeper_tick(t0 + Duration::from_secs(570));
        for s in 0..=12 {
            d.keeper_tick(t0 + Duration::from_secs(600) + wifi::KEEPER_LOOK * s);
        }
        assert!(wifi::fallback_on(&k) && wifi::keepers_running(&k).is_empty(), "no marker: the fallback stays");
        wifi::keeper_scratch_end(&k);
    }

    /// A new link set-up asks for the link again (2 Dec 2026): applying it removes btd's fallback flag, and the mark of
    /// one that lapsed this boot (3 Dec 2026: the driver changed something); stored and not yet applied, both stand.
    #[test]
    fn a_new_link_set_up_ends_the_links_fallback() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let r = format!("/tmp/ocbmd_selftest_fallback_{}", std::process::id());
        std::fs::create_dir_all(&r).unwrap();
        let mut d = td();
        d.wifi.keeper = wifi::KeeperAt {
            fallback: format!("{r}/wifi_link_fallback"),
            lapsed: format!("{r}/wifi_link_fallback_lapsed"),
            ..wifi::KeeperAt::adapter()
        };
        std::fs::write(&d.wifi.keeper.fallback, "channel=6 after=35\n").unwrap();
        std::fs::write(&d.wifi.keeper.lapsed, "1\n").unwrap();
        let lapsed = |d: &Daemon| std::path::Path::new(&d.wifi.keeper.lapsed).exists();
        d.handle_mgmt(&v1(0x74, "net", &"cd".repeat(32)));
        assert!(wifi::fallback_on(&d.wifi.keeper) && lapsed(&d), "stored, not applied yet: the link still given up");
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        assert!(!wifi::fallback_on(&d.wifi.keeper), "applied: the link asked for again");
        assert!(!lapsed(&d), "and btd may give it up again");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Hotspot -> ap is a mode change, not a band change: the AP restarts on the band, no trial (the head unit joins the
    /// AP by hand, as at a first set-up); a band change in mode ap is on trial; a v1 then ends the trial and leaves mode
    /// ap (no AP kept, the listener back on the station's network, round 1's MGMT_INFO object).
    #[test]
    fn a_mode_change_is_no_trial_and_a_v1_ends_one() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        let mut d = td();
        d.handle_mgmt(&v1(0x74, "net", &"cd".repeat(32)));
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        let ap_flag = |d: &Daemon| d.wifi.shared.as_ref().map(|s| s.ap.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(ap_flag(&d), Some(false), "the hotspot mode: the station's network");
        let at = v2_applied(&mut d, 0x74, 0x05);
        let c = wifi::read_link_conf(wifi::LINK_FILE).unwrap();
        assert_eq!((c.ap, c.band_prev, c.ssid.as_str()), (Some(wifi::Band::G5), None, ""), "hotspot -> ap on 5 GHz: no trial, no hotspot");
        assert!(d.wifi.trial.is_none() && d.wifi.apk.restart && ap_flag(&d) == Some(true), "the AP to the band at once; the AP's network");
        assert!(d.wifi.info().ends_with(",\"band_pending\":false,\"usb_only\":false}"), "{}", d.wifi.info());
        d.wifi.apk.restart = false;
        let at2 = v2_applied(&mut d, 0x74, 0x02);
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).unwrap().band_prev, Some(wifi::Band::G5), "5 -> 2.4 in mode ap: on trial");
        assert_eq!(d.wifi.trial, Some(at2));
        assert!(at2 >= at);
        let _ = mgmt_acks(&mut d); // the ACKs so far
        d.handle_mgmt(&v1(0x74, "net", &"cd".repeat(32)));
        assert_eq!(mgmt_acks(&mut d), vec![(p::MGMT_WIFI_LINK, 0)]);
        let (at3, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at3, false);
        let c = wifi::read_link_conf(wifi::LINK_FILE).unwrap();
        assert_eq!((c.ap, c.band_prev, c.ssid.as_str()), (None, None, "net"), "ap -> hotspot: no band, nothing on trial");
        assert!(d.wifi.trial.is_none() && !d.wifi.apk.restart && ap_flag(&d) == Some(false), "the trial over; no AP kept");
        assert!(d.wifi.info().starts_with("{\"mode\":\"hotspot\""), "{}", d.wifi.info());
        d.wifi_tick(at3 + wifi::BAND_TRIAL, false);
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).unwrap().ap, None, "nothing goes back after a mode change");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    #[test]
    fn a_wifi_hosts_own_new_key_closes_its_link_after_the_ack() {
        let _l = wifi_file_lock();
        ap_named();
        let mut d = td_wifi();
        let first = wifi::LinkConf::on_hotspot(ocbm_link::LinkKey([0x31; 32]), "net", &"cd".repeat(32));
        wifi::store(Some(&first), wifi::LINK_FILE).unwrap();
        d.wifi.conf = Some(first);
        let (l, _o, mut host) = wifi::test_link(9);
        d.wifi.links.push(l);
        let t = Instant::now();
        assert_eq!(d.admit(Via::Wifi(9), p::CH_CTRL, &hello(0x0900_0009, b""), t), Admit::Take);
        // The same hotspot, a new key: stored, ACKed over the link, then the link closes.
        d.handle_mgmt(&v1(0x32, "net", &"cd".repeat(32)));
        let (at, came, _) = d.wifi.pending.clone().unwrap();
        assert_eq!(came, Some(Via::Wifi(9)));
        d.wifi_tick(at, false);
        assert!(d.wifi.pending.is_none());
        assert_eq!(d.wifi.conf.as_ref().map(|c| c.key.0), Some([0x32; 32]));
        assert!(!d.wifi.apk.restart, "the hotspot mode: no AP kept, none restarted");
        host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut b = [0u8; 16];
        assert!(matches!(host.read(&mut b), Ok(0) | Err(_)), "the host's link was closed");
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// ADDENDUM 24 (agent B's proposal as adopted): a v2 is mode `ap`, ACKed with the AP the head unit joins, B's ACK
    /// vector byte for byte; one the box cannot name the AP for is refused and changes nothing; applied, the box takes
    /// Wi-Fi hosts on its AP and restarts the AP on the band; the same v2 again names the AP again and moves nothing;
    /// another band moves it.
    #[test]
    fn a_v2_is_mode_ap_and_its_ack_names_the_ap_the_head_unit_joins() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let root = wifi::AP_ROOT;
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(format!("{root}/etc/ocbm")).unwrap();
        let v2 = |band: u8| [&[p::MGMT_WIFI_LINK, 2][..], &[0x11; 32], &[band]].concat();
        let acks = |d: &mut Daemon| -> Vec<Vec<u8>> {
            sent_lo(d).into_iter().filter(|(ch, _, pl)| *ch == p::CH_MGMT && pl.first() == Some(&p::MGMT_ACK)).map(|(_, _, pl)| pl).collect()
        };
        let mut d = td();
        d.handle_mgmt(&v2(0x02));
        assert_eq!(acks(&mut d), vec![vec![p::MGMT_ACK, p::MGMT_WIFI_LINK, 1]], "no name decided yet: refused");
        assert!(!std::path::Path::new(wifi::LINK_FILE).exists() && d.wifi.pending.is_none(), "nothing changed");
        std::fs::write(format!("{root}/etc/carplay_ident"), "CarLink-0000\n").unwrap();
        std::fs::write(format!("{root}/etc/hostapd.conf"), "ssid=CarLink-0000\nwpa_passphrase=example-pass\nchannel=36\n").unwrap();
        d.handle_mgmt(&v2(0x02));
        let want = "820e000c4361724c696e6b2d303030300c6578616d706c652d70617373";
        assert_eq!(acks(&mut d).iter().map(|a| ocbm_link::hex(a)).collect::<Vec<_>>(), vec![want.to_string()], "B's vector");
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).and_then(|c| c.ap), Some(wifi::Band::G24));
        let (at, came, before) = d.wifi.pending.take().unwrap();
        assert_eq!((came, before.is_none()), (Some(Via::Usb), true));
        d.wifi_apply(came, before, at, false);
        assert!(d.wifi.on && d.wifi.shared.is_some() && d.wifi.apk.restart, "listening on the AP; the AP to move to the band");
        assert!(d.wifi.info().starts_with("{\"mode\":\"ap\",\"state\":\"off\",\"ap_band\":\"2.4\""), "{}", d.wifi.info());
        // The same v2 again (over the USB session that holds the box): the AP named again, nothing moved.
        d.wifi.apk.restart = false;
        d.handle_mgmt(&v2(0x02));
        assert_eq!(acks(&mut d).iter().map(|a| ocbm_link::hex(a)).collect::<Vec<_>>(), vec![want.to_string()]);
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        assert!(!d.wifi.apk.restart, "the same mode and band: the AP stays as it is");
        // Another band: the AP moves.
        d.handle_mgmt(&v2(0x05));
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        assert!(d.wifi.apk.restart && d.wifi.conf.as_ref().and_then(|c| c.ap) == Some(wifi::Band::G5));
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The AP layer's mark the band's trial reads (wifi::AP_LINK_MARK, "<band asked> <channel run>"), set or removed;
    /// held under wifi_file_lock.
    fn ap_mark(m: Option<&str>) {
        match m {
            Some(t) => std::fs::write(wifi::AP_LINK_MARK, t).unwrap(),
            None => {
                let _ = std::fs::remove_file(wifi::AP_LINK_MARK);
            }
        }
    }

    /// A v2 (`key`, `band`) stored over USB and applied, as the loop applies it half a second after the ACK; the apply's
    /// time.
    fn v2_applied(d: &mut Daemon, key: u8, band: u8) -> Instant {
        d.handle_mgmt(&v2(key, band));
        let (at, came, before) = d.wifi.pending.take().expect("stored");
        d.wifi_apply(came, before, at, false);
        at
    }

    /// The owner's rule of 27 Nov 2026: a band changed while a link exists is on trial (MGMT_INFO's band_pending), and
    /// with no Wi-Fi host on the new band within BAND_TRIAL the box goes back to the band before by itself: on flash, the
    /// key kept, the AP moved by ApKeep's rule for an AP of another band (`back`: not while a phone's CarPlay uses it).
    #[test]
    fn a_band_change_with_no_wifi_host_on_the_new_band_goes_back_by_itself() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        ap_mark(None);
        let mut d = td();
        v2_applied(&mut d, 0x71, 0x02);
        assert!(d.wifi.trial.is_none() && d.wifi.info().ends_with(",\"band_pending\":false,\"usb_only\":false}"), "a first set-up: nothing to undo");
        let at = v2_applied(&mut d, 0x71, 0x05);
        let c = wifi::read_link_conf(wifi::LINK_FILE).unwrap();
        assert_eq!((c.ap, c.band_prev), (Some(wifi::Band::G5), Some(wifi::Band::G24)), "on flash: 5 GHz on trial, 2.4 kept");
        assert_eq!(d.wifi.trial, Some(at), "its time runs from the apply");
        assert!(d.wifi.apk.restart, "the AP moves to 5 GHz at once, as for any change asked");
        let info = d.wifi.info();
        assert!(info.contains("\"ap_band\":\"5\"") && info.ends_with(",\"band_pending\":true,\"usb_only\":false}"), "{info}");
        d.wifi_tick(at + wifi::BAND_TRIAL - Duration::from_secs(1), false); // (ApKeep's look raises: no AP on the host)
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).unwrap().ap, Some(wifi::Band::G5), "not before its time");
        d.wifi_tick(at + wifi::BAND_TRIAL, false); // (ApKeep's next look is 2 s on: `back` left for it)
        let c = wifi::read_link_conf(wifi::LINK_FILE).unwrap();
        assert_eq!((c.ap, c.band_prev, c.key.0), (Some(wifi::Band::G24), None, [0x71; 32]), "back to 2.4 GHz on flash, the key kept");
        assert!(d.wifi.trial.is_none() && d.wifi.apk.back, "done once; the AP to move by the rule for another band's AP");
        let info = d.wifi.info();
        assert!(info.contains("\"ap_band\":\"2.4\"") && info.ends_with(",\"band_pending\":false,\"usb_only\":false}"), "{info}");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// A Wi-Fi host's completed handshake keeps the band on trial, but only while the AP runs it (its mark): one made on
    /// the band before, the AP not moved yet, keeps nothing; the bench lever's interface is not the AP (not testable
    /// here: its file is a fixed path). Kept, the band before is forgotten on flash and nothing goes back.
    #[test]
    fn a_wifi_host_on_the_new_band_keeps_it_and_one_on_the_band_before_does_not() {
        let _l = wifi_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        let mut d = td();
        v2_applied(&mut d, 0x72, 0x02);
        let at = v2_applied(&mut d, 0x72, 0x05);
        ap_mark(Some("2.4 6\n"));
        d.wifi_band_heard();
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).unwrap().band_prev, Some(wifi::Band::G24), "the AP still on 2.4: nothing kept");
        ap_mark(Some("5 36\n"));
        d.handle_mgmt(&v2(0x72, 0x05)); // the same v2 again, its apply not yet due
        d.wifi_band_heard();
        assert!(d.wifi.trial.is_some(), "a set-up still to apply: nothing kept meanwhile");
        let (pat, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, pat, false);
        assert_eq!(d.wifi.trial, Some(at), "the same band again: the trial's time as it was");
        d.wifi_band_heard();
        let c = wifi::read_link_conf(wifi::LINK_FILE).unwrap();
        assert_eq!((c.ap, c.band_prev), (Some(wifi::Band::G5), None), "the AP on 5 GHz: kept, 2.4 forgotten on flash");
        assert!(d.wifi.trial.is_none() && d.wifi.info().ends_with(",\"band_pending\":false,\"usb_only\":false}"));
        d.wifi_tick(at + wifi::BAND_TRIAL, false);
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).unwrap().ap, Some(wifi::Band::G5), "nothing goes back");
        // Kept, then 2.4 GHz again: on trial back to 5. The band before asked again by the host ends that trial.
        v2_applied(&mut d, 0x72, 0x02);
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).unwrap().band_prev, Some(wifi::Band::G5));
        v2_applied(&mut d, 0x72, 0x05);
        assert!(d.wifi.trial.is_none() && wifi::read_link_conf(wifi::LINK_FILE).unwrap().band_prev.is_none(), "back by the host: no trial");
        d.wifi.stop();
        ap_mark(None);
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// The trial survives a restart and a power cut in the link file (band_prev), and each start gives it the whole time
    /// again (wifi::Side::resume_trial). A link file changed under ocbmd (a stick's OCBM_WIFI_RESET removed it) is never
    /// written back by the trial; the link removed ends it.
    #[test]
    fn a_trial_kept_from_before_a_start_runs_again_and_a_file_removed_under_ocbmd_stays_removed() {
        let _l = wifi_file_lock();
        ap_named();
        let on_trial = wifi::LinkConf::on_ap(ocbm_link::LinkKey([0x73; 32]), wifi::Band::G5, Some(wifi::Band::G24));
        wifi::store(Some(&on_trial), wifi::LINK_FILE).unwrap();
        let conf = wifi::read_link_conf(wifi::LINK_FILE);
        assert_eq!(conf.as_ref(), Some(&on_trial), "the trial on flash, as the next start reads it");
        let mut d = td_wifi();
        d.wifi.conf = conf;
        let t0 = Instant::now();
        d.wifi.resume_trial(t0);
        assert_eq!(d.wifi.trial, Some(t0), "the whole time again from this start");
        let _ = std::fs::remove_file(wifi::LINK_FILE); // OCBM_WIFI_RESET on a stick, ocbmd still running
        d.wifi_tick(t0 + wifi::BAND_TRIAL, false);
        assert!(!std::path::Path::new(wifi::LINK_FILE).exists(), "not written back");
        assert!(d.wifi.trial.is_none(), "and not tried again");
        wifi::store(Some(&on_trial), wifi::LINK_FILE).unwrap();
        d.wifi.trial = Some(t0);
        d.handle_mgmt(&[p::MGMT_WIFI_LINK]);
        let (at, came, before) = d.wifi.pending.take().unwrap();
        d.wifi_apply(came, before, at, false);
        assert!(d.wifi.trial.is_none() && d.wifi.conf.is_none(), "the link removed: no trial");
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    #[test]
    fn mgmt_info_carries_the_wifi_link_object() {
        let d = td();
        let j = d.box_info_json();
        assert!(j.contains("\"wifi_link\":{\"mode\":\"off\",\"state\":\"off\",\"channel\":0,\"ap_channel\":"), "{j}");
        assert!(j.ends_with("}}"), "{j}");
    }

    // ---- M2: the session this adapter starts with no host ----------------------------------------------------------

    fn subscribe(d: &mut Daemon, cfg: &[u8]) {
        let mut pl = vec![p::CT_SUBSCRIBE];
        pl.extend_from_slice(cfg);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &pl);
    }

    fn sevs(d: &mut Daemon) -> Vec<u8> {
        sent(d).into_iter().filter(|(_, _, pl)| pl.first() == Some(&p::CT_SESSION_EVENT)).map(|(_, _, pl)| pl[1]).collect()
    }

    #[test]
    fn a_self_started_session_holds_presence_with_the_kept_config_and_no_heartbeat_watchdog() {
        let _flag = presence_flag_lock();
        std::fs::write(SESSION_CFG_FILE, b"cfg: kept\n").unwrap();
        let mut d = td();
        let t0 = Instant::now();
        d.self_session_start(t0);
        assert!(d.present && !d.subscribed && d.selfs.is_some());
        assert_eq!(d.cfg, b"cfg: kept\n");
        assert_eq!(std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(), "1", "the supervisor's session start");
        // No host, no heartbeat: nothing ends it before SELF_FIRST_WAIT.
        d.presence_tick(t0 + HEARTBEAT_GRACE + Duration::from_secs(5));
        assert!(d.present && d.selfs.is_some());
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
    }

    #[test]
    fn a_kept_config_that_says_wireless_false_starts_nothing() {
        let _flag = presence_flag_lock();
        std::fs::write(SESSION_CFG_FILE, b"name: x\nwireless: false\n").unwrap();
        let mut d = td();
        d.self_session_start(Instant::now());
        assert!(!d.present && d.selfs.is_none());
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
        assert!(cfg_wireless_off(b"  Wireless:   FALSE") && !cfg_wireless_off(b"wireless: true\n"));
    }

    #[test]
    fn a_host_with_the_same_config_attaches_to_the_running_session_without_a_restart() {
        let _flag = presence_flag_lock();
        std::fs::write(SESSION_CFG_FILE, b"cfg: kept\n").unwrap();
        let mut d = td();
        d.self_session_start(Instant::now());
        let _ = sent(&mut d);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0001, b""));
        subscribe(&mut d, b"cfg: kept\n");
        assert!(d.rekey_av, "fresh A/V keys and a keyframe for the attached host");
        assert!(d.attach_live, "the live CT_PROJ_MODE after the replay");
        assert!(d.rearm_deadline.is_none(), "no presence dip: the session goes on");
        assert!(d.present && d.subscribed && d.selfs.as_ref().is_some_and(|s| s.attached));
        assert_eq!(sevs(&mut d), vec![p::SEV_HOST_PRESENT]);
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
    }

    #[test]
    fn a_host_with_another_config_restarts_the_session_with_its_own() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
        let mut d = td();
        d.self_session_start(Instant::now()); // no kept config: compiled defaults
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0002, b""));
        subscribe(&mut d, b"cfg: the head unit's\n");
        assert!(d.rearm_deadline.is_some(), "the supervisor's re-arm: the session starts again with the host's config");
        assert!(!d.attach_live && !d.rekey_av);
        assert_eq!(d.selfs.as_ref().unwrap().cfg, b"cfg: the head unit's\n");
        assert_eq!(std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(), "0", "the dip the supervisor sees");
    }

    #[test]
    fn a_host_that_leaves_a_self_started_session_leaves_it_running_for_the_hold_then_it_ends() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        std::fs::write(SESSION_CFG_FILE, b"cfg: kept\n").unwrap();
        let mut d = td();
        d.self_session_start(Instant::now());
        subscribe(&mut d, b"cfg: kept\n");
        let _ = sent(&mut d);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(d.present && !d.subscribed, "CT_STOP: the session goes on, the host's subscription goes");
        let left = d.selfs.as_ref().unwrap().left.expect("the hold runs");
        assert!(sevs(&mut d).is_empty(), "a host that sent CT_STOP is not signalled");
        d.presence_tick(left + SELF_HOLD - Duration::from_secs(1));
        assert!(d.present, "within the hold");
        // A host back within the hold attaches again.
        subscribe(&mut d, b"cfg: kept\n");
        assert!(d.selfs.as_ref().unwrap().attached && d.rekey_av);
        // Its heartbeat stops: the session goes on again, and the stalled host is told to re-subscribe.
        let _ = sent(&mut d);
        d.last_hb = Some(Instant::now() - HEARTBEAT_GRACE - Duration::from_secs(1));
        d.presence_tick(Instant::now());
        assert!(d.present && !d.subscribed);
        assert_eq!(sevs(&mut d), vec![p::SEV_HOST_GONE]);
        // Nobody within SELF_HOLD: it ends, and none starts again this boot.
        let left = d.selfs.as_ref().unwrap().left.unwrap();
        d.presence_tick(left + SELF_HOLD);
        assert!(!d.present && d.selfs.is_none());
        assert_eq!(std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(), "0");
        assert!(std::path::Path::new(SELF_OVER_FILE).exists() && !self_start_wanted());
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
    }

    /// One metadata seam record of JSON: `[u32 BE "META"][u32 BE len][0x02][json]`.
    fn meta_rec(json: &str) -> Vec<u8> {
        let mut r = b"META".to_vec();
        r.extend_from_slice(&((1 + json.len()) as u32).to_be_bytes());
        r.push(0x02);
        r.extend_from_slice(json.as_bytes());
        r
    }

    /// The CH_METADATA bytes queued for the host, as one stream.
    fn meta_out(d: &mut Daemon) -> Vec<u8> {
        sent_lo(d).into_iter().filter(|(ch, _, _)| *ch == p::CH_METADATA).flat_map(|(_, _, pl)| pl).collect()
    }

    /// ADDENDUM 8 (a): in Wi-Fi mode what the phone said on the metadata seam while no host held the box goes to a host
    /// that attaches, after its SUBSCRIBE; to the same host back after a lost link; and, asked for inside a record, at
    /// that record's end. The session's end empties it.
    #[test]
    fn the_sessions_metadata_goes_to_a_host_that_attaches_and_to_the_same_host_back() {
        let _flag = presence_flag_lock();
        std::fs::write(SESSION_CFG_FILE, b"cfg: kept\n").unwrap();
        let np = meta_rec(r#"{"kind":"nowPlaying","title":"t","playbackStatus":1}"#);
        let loc = meta_rec(r#"{"kind":"location","state":"start"}"#);
        let both = [&np[..], &loc[..]].concat();
        let mut d = td_wifi();
        d.self_session_start(Instant::now());
        // As the loop forwards the :9004 seam while the session runs parked: as it came (to the sink: nobody holds it).
        d.metadata_chunk(p::F_SOM | p::F_EOM, &both);
        assert_eq!(meta_out(&mut d), both);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0003, b""));
        subscribe(&mut d, b"cfg: kept\n");
        assert!(d.attach_live && d.rekey_av);
        assert_eq!(meta_out(&mut d), both, "replayed after the SUBSCRIBE");
        // Its link lost with no CT_STOP (ss.attached stays true); the same host back within the heartbeat grace, with a
        // record of the seam half through.
        d.attach_live = false;
        let tick = meta_rec(r#"{"kind":"nowPlaying","elapsedMs":5}"#);
        d.metadata_chunk(p::F_SOM | p::F_EOM, &tick[..7]);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0003, b""));
        assert!(d.host_reattached);
        subscribe(&mut d, b"cfg: kept\n");
        assert!(d.selfs.as_ref().is_some_and(|s| s.attached), "not the attach branch: the same host's own");
        assert!(d.attach_live, "C: the live CT_PROJ_MODE for the same host back as well");
        assert!(meta_out(&mut d).is_empty(), "the replay waits for the end of the record under way");
        let veh = meta_rec(r#"{"kind":"vehicleStatus","state":"start","want":[3]}"#);
        d.metadata_chunk(p::F_SOM | p::F_EOM, &[&tick[7..], &veh[..]].concat());
        let want = [&tick[7..], &np[..], &loc[..], &tick[..], &veh[..]].concat();
        assert_eq!(meta_out(&mut d), want, "the record's end, the replay (that record in it), then the rest");
        d.go_idle(false);
        assert!(d.meta_keep.replay().is_empty(), "the session is over");
        let _ = std::fs::remove_file(SESSION_CFG_FILE);

        // A box with no Wi-Fi link set up is 2.7.1's: the seam passes untouched, nothing is kept, a reattach gets no
        // replay.
        let mut usb = td();
        usb.metadata_chunk(p::F_SOM | p::F_NEW_SOURCE, &both);
        assert_eq!(sent_lo(&mut usb), vec![(p::CH_METADATA, p::F_SOM | p::F_NEW_SOURCE, both.clone())]);
        assert!(usb.meta_keep.replay().is_empty());
        for _ in 0..2 {
            usb.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0004, b""));
            subscribe(&mut usb, b"cfg: x\n");
        }
        assert!(meta_out(&mut usb).is_empty() && usb.rekey_av);
        assert!(!usb.attach_live, "C: nor the live mode (USB-only: 2.7.1's reattach)");
        usb.go_idle(false);
    }

    /// C: in Wi-Fi mode the same host back over a session it started itself (no M2) gets the live CT_PROJ_MODE after
    /// the replay as well; a fresh session, and a config re-push with no HELLO, do not.
    #[test]
    fn the_same_host_back_over_a_running_session_is_told_it_runs_at_once() {
        let _flag = presence_flag_lock();
        let mut d = td_wifi();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0005, b""));
        subscribe(&mut d, b"cfg: y\n");
        assert!(!d.attach_live, "a fresh session: nothing to attach to");
        subscribe(&mut d, b"cfg: y\n");
        assert!(!d.attach_live, "a config re-push (no HELLO): the host never left");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0005, b""));
        subscribe(&mut d, b"cfg: y\n");
        assert!(d.attach_live && d.rekey_av, "the same host back: told at once, fresh keys");
        d.go_idle(false);
    }

    #[test]
    fn a_self_started_session_no_host_comes_to_ends_after_the_first_wait() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        let mut d = td();
        let t0 = Instant::now();
        d.self_session_start(t0);
        d.presence_tick(t0 + SELF_FIRST_WAIT - Duration::from_secs(1));
        assert!(d.present);
        d.presence_tick(t0 + SELF_FIRST_WAIT);
        assert!(!d.present && d.selfs.is_none());
        let _ = std::fs::remove_file(SELF_OVER_FILE);
    }

    /// ADDENDUM 9: the hotspot heard on another channel than the AP's and no host attached: the session starts again,
    /// once (the supervisor's re-arm), so the AP's next start takes the hotspot's channel; never on a stale word, never
    /// twice, and its first wait runs again from there. The parked mark is there while no host is attached.
    #[test]
    fn a_self_started_session_with_no_host_starts_again_once_when_the_hotspot_is_heard_elsewhere() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        let parked = || std::path::Path::new(wifi::PARKED_FLAG).exists();
        let state = |at: u64| format!("iface=sta0\nstate=joining\nchannel=0\nseen=6 {at}\nelsewhere=6 {at}\n");
        let now_s = box_common::timeline::now_ms().unwrap() / 1000;
        let mut d = td();
        let t0 = Instant::now();
        d.self_session_start(t0);
        assert!(parked(), "the adapter's own session, no host: parked");
        std::fs::write(wifi::STA_STATE, state(now_s.saturating_sub(SELF_MOVE_FRESH + 5))).unwrap();
        d.presence_tick(t0 + Duration::from_secs(1));
        assert!(d.rearm_deadline.is_none() && !d.selfs.as_ref().unwrap().moved, "the keeper's word too old: nothing");
        std::fs::write(wifi::STA_STATE, state(now_s)).unwrap();
        d.presence_tick(t0 + Duration::from_secs(2));
        assert!(d.rearm_deadline.is_none(), "read again only every SELF_MOVE_LOOK");
        let moved = t0 + Duration::from_secs(4);
        d.presence_tick(moved);
        assert!(d.rearm_deadline.is_some() && d.present, "the re-arm: the flag dips, the host-facing presence stays");
        assert_eq!(std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(), "0");
        assert!(d.selfs.as_ref().is_some_and(|s| s.moved && s.started == moved) && parked());
        d.presence_tick(moved + REARM_HOLD + Duration::from_secs(1));
        let flag = || std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim().to_string();
        assert_eq!(flag(), "1", "back up: the session starts again");
        d.presence_tick(moved + Duration::from_secs(10));
        assert!(d.rearm_deadline.is_none(), "never twice");
        d.presence_tick(moved + SELF_FIRST_WAIT - Duration::from_secs(1));
        assert!(d.selfs.is_some(), "its first wait runs from the move");
        d.presence_tick(moved + SELF_FIRST_WAIT);
        assert!(d.selfs.is_none() && !parked(), "then it ends, and the mark goes");
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        let _ = std::fs::remove_file(wifi::STA_STATE);
    }

    #[test]
    fn a_self_started_session_a_host_is_attached_to_is_never_moved() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        std::fs::write(SESSION_CFG_FILE, b"cfg: kept\n").unwrap();
        let now_s = box_common::timeline::now_ms().unwrap() / 1000;
        let mut d = td();
        let t0 = Instant::now();
        d.self_session_start(t0);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0009, b""));
        subscribe(&mut d, b"cfg: kept\n");
        assert!(!std::path::Path::new(wifi::PARKED_FLAG).exists(), "a host attached: not parked");
        let word = format!("iface=sta0\nstate=joining\nchannel=0\nelsewhere=6 {now_s}\n");
        std::fs::write(wifi::STA_STATE, word).unwrap();
        d.presence_tick(t0 + Duration::from_secs(3));
        assert!(d.rearm_deadline.is_none() && !d.selfs.as_ref().unwrap().moved, "nothing moves under a host");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(std::path::Path::new(wifi::PARKED_FLAG).exists(), "the host left: parked again");
        d.go_idle(false);
        d.selfs = None;
        wifi::set_parked(false);
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
        let _ = std::fs::remove_file(wifi::STA_STATE);
    }

    #[test]
    fn the_keepers_elsewhere_word_is_read_with_its_age() {
        let full = "iface=sta0\nstate=joining\nchannel=0\nseen=6 100\nelsewhere=6 100\n";
        assert_eq!(wifi::elsewhere(full, 120, 30), Some(6));
        assert_eq!(wifi::elsewhere("elsewhere=11 100\n", 131, 30), None, "older than 30 s");
        assert_eq!(wifi::elsewhere("elsewhere=11 100\n", 101, 30), Some(11));
        assert_eq!(wifi::elsewhere("elsewhere=11 200\n", 101, 30), None, "said after now: not this boot's");
        assert_eq!(wifi::elsewhere("seen=6 100\n", 100, 30), None);
        assert_eq!(wifi::elsewhere("elsewhere=0 100\n", 100, 30), None);
        assert_eq!(wifi::elsewhere("elsewhere=x 100\n", 100, 30), None);
        let s = wifi::parse_sta_state(full);
        assert!(!s.joined && s.channel == 0 && s.iface == "sta0", "the lines after channel= change nothing else");
    }

    #[test]
    fn the_session_config_is_kept_only_while_the_link_is_set_up() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
        let mut d = td();
        subscribe(&mut d, b"cfg: a\n");
        assert!(!std::path::Path::new(SESSION_CFG_FILE).exists(), "no link: the config stays ephemeral, as in 2.7.1");
        d.wifi.conf = Some(wifi::LinkConf::on_hotspot(ocbm_link::LinkKey([1; 32]), "", ""));
        subscribe(&mut d, b"cfg: b\n");
        assert_eq!(std::fs::read(SESSION_CFG_FILE).unwrap(), b"cfg: b\n");
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
    }

    // ---- M3: a set-up session over the set-up network ----------------------------------------------------------------

    /// A set-up link pushed on `d` as the loop's set-up links are: its output's read end, the host's socket.
    fn setup_link_on(d: &mut Daemon, id: u64) -> (File, TcpStream) {
        let (mut l, out, host) = wifi::test_link(id);
        l.setup = true;
        d.wifi.links.push(l);
        (out, host)
    }

    fn closed(host: &mut TcpStream) -> bool {
        host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut b = [0u8; 16];
        matches!(host.read(&mut b), Ok(0) | Err(_))
    }

    /// Through the loop's own per-frame call (Daemon::link_frame): the set-up session's HELLO and MGMT_WIFI_LINK are
    /// answered on its link, with CAP_WIFI_LINK alone, and nothing of the daemon's own session changes (its queues,
    /// sequence, host instance, the install's heard/answered records, USB's output); then the box takes Wi-Fi hosts,
    /// the window ends, and the set-up link closes.
    #[test]
    fn a_set_up_session_is_answered_on_its_link_and_touches_nothing_of_the_session() {
        let _l = wifi_file_lock();
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        let mut d = td(); // no Wi-Fi mode: the loop's output is USB's
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        (d.heard, d.answered) = (false, false); // a fresh boot's: no host heard yet
        d.send(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT]); // a frame queued for USB's host
        let (seq, queued) = (d.seq, d.out_hi.len());
        let (mut out, mut host) = setup_link_on(&mut d, 1 << 33);
        let t = Instant::now();
        assert!(d.link_frame(0, p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x5e70_0001, b"head unit"), t));
        assert!(d.link_frame(0, p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x5e70_0001, b"head unit"), t), "a HELLO again (Carlink's 500 ms)");
        // The hotspot mode's set-up (v1) over the set-up network, as in round 1 (v2's is the next test).
        assert!(d.link_frame(0, p::CH_MGMT, p::F_SOM | p::F_EOM, &v1(0x41, "Example Hotspot", &"ef".repeat(32)), t));
        let got = frames_out(&mut out);
        let acks: Vec<_> = got.iter().filter(|(_, _, pl)| pl.first() == Some(&p::CT_HELLO_ACK)).collect();
        assert_eq!(acks.len(), 2, "{got:?}");
        assert_eq!(u32::from_le_bytes([acks[0].2[2], acks[0].2[3], acks[0].2[4], acks[0].2[5]]), p::CAP_WIFI_LINK, "no other capability");
        let mgmt: Vec<_> = got.iter().filter(|(ch, _, _)| *ch == p::CH_MGMT).map(|(_, _, pl)| pl.clone()).collect();
        assert_eq!(mgmt, vec![vec![p::MGMT_ACK, p::MGMT_WIFI_LINK, 0]], "{got:?}");
        assert_eq!(wifi::read_link_conf(wifi::LINK_FILE).map(|c| (c.ssid, c.ap)), Some(("Example Hotspot".to_string(), None)));
        assert_eq!((d.seq, d.out_hi.len()), (seq, queued), "the session's sequence and queues untouched");
        assert!(d.host_instance.is_none() && d.host_name.is_none() && !d.heard && !d.answered, "no host for the install's trials");
        assert!(d.wifi.via.is_none() && d.wifi.usb_out.is_none(), "it never held the box");
        let (at, came, _) = d.wifi.pending.clone().unwrap();
        assert_eq!(came, Some(Via::Wifi(1 << 33)));
        d.wifi_tick(at, false);
        assert!(d.wifi.on, "the box takes Wi-Fi hosts now");
        assert!(d.wifi.usb_out.is_some(), "USB's output waits aside, as at a Wi-Fi-mode start");
        assert_eq!(d.setup.phase, setup::Phase::Over, "one set-up a window");
        assert!(closed(&mut host), "the set-up link closed after its ACK");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// ADDENDUM 24 over the set-up network: its two messages as before, the v2 answered on the set-up link with the AP
    /// the head unit then joins; applied, the box listens on that AP and raises it on the band (its set-up network goes).
    #[test]
    fn a_set_up_session_takes_a_v2_and_its_ack_names_the_real_ap() {
        let _l = wifi_file_lock();
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let root = wifi::AP_ROOT;
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(format!("{root}/etc/ocbm")).unwrap();
        std::fs::write(format!("{root}/etc/carplay_ident"), "CarLink-0000\n").unwrap();
        std::fs::write(format!("{root}/etc/hostapd.conf"), "ssid=CarLink-0000\nwpa_passphrase=example-pass\n").unwrap();
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (mut out, mut host) = setup_link_on(&mut d, 1 << 34);
        let t = Instant::now();
        assert!(d.link_frame(0, p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x5e70_0002, b"head unit"), t));
        let v2 = [&[p::MGMT_WIFI_LINK, 2][..], &[0x11; 32], &[0x02]].concat();
        assert!(d.link_frame(0, p::CH_MGMT, p::F_SOM | p::F_EOM, &v2, t));
        let got = frames_out(&mut out);
        let want = "820e000c4361724c696e6b2d303030300c6578616d706c652d70617373";
        assert!(got.iter().any(|(ch, _, pl)| *ch == p::CH_MGMT && ocbm_link::hex(pl) == want), "{got:?}");
        let (at, came, _) = d.wifi.pending.clone().unwrap();
        d.wifi_apply(came, None, at, false);
        assert!(d.wifi.on && d.wifi.apk.restart && d.wifi.shared.is_some());
        assert_eq!(d.setup.phase, setup::Phase::Over, "one set-up a window");
        assert!(closed(&mut host), "the set-up link closed after its ACK");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Two messages and nothing else: the clock, the info (bonded phones' addresses, the serial), the console, a
    /// subscription or a removal close the set-up link, and nothing is answered or done.
    #[test]
    fn a_set_up_session_carries_hello_and_mgmt_wifi_link_and_nothing_else() {
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let mut settime = vec![p::CT_SETTIME];
        settime.extend_from_slice(&1_700_000_000u64.to_le_bytes());
        for (ch, pl) in [
            (p::CH_CTRL, settime),
            (p::CH_MGMT, vec![p::MGMT_GET_INFO]),
            (p::CH_CTRL, vec![p::CT_MODE_SELECT, p::MODE_CONSOLE]),
            (p::CH_CTRL, vec![p::CT_SUBSCRIBE]),
            (p::CH_MGMT, vec![p::MGMT_WIFI_LINK]), // the removal: no body
            (p::CH_FILE, vec![p::FILE_OPEN]),
        ] {
            let (mut out, _host) = setup_link_on(&mut d, 1 << 34);
            assert!(!d.link_frame(0, ch, p::F_SOM | p::F_EOM, &pl, Instant::now()), "ch {ch:#06x} {:02x?}", &pl[..1]);
            assert!(frames_out(&mut out).is_empty() && d.out_lo.is_empty() && d.out_hi.is_empty(), "nothing answered");
            d.wifi.links.clear();
        }
        assert!(d.wifi.pending.is_none() && d.ptm.is_none() && !d.subscribed);
    }

    /// TO_LINK from the exchange's end, in all: with no Wi-Fi mode, the window over, and a MGMT_WIFI_LINK stored,
    /// there is still no set-up link past it. A second set-up link, or one after the window, is closed at once.
    #[test]
    fn a_set_up_link_has_its_limit_whatever_the_window_and_only_one_is_open() {
        let mut d = td();
        let (_out, mut host) = setup_link_on(&mut d, 1 << 35);
        wifi::test_opened(&d.wifi.links[0]); // a head unit's: its first record opened
        assert_eq!(setup::TO_LINK, Duration::from_secs(180), "ADDENDUM 5: the driver compares the code first");
        let since = d.wifi.links[0].since;
        d.setup.linked = true; // no exemption once its MGMT_WIFI_LINK was stored
        d.wifi_tick(since + setup::TO_LINK - Duration::from_secs(1), false);
        host.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut b = [0u8; 16];
        assert!(matches!(host.read(&mut b), Err(_)), "still open before its limit");
        d.wifi_tick(since + setup::TO_LINK, false);
        assert!(closed(&mut host), "closed at TO_LINK, the window over (phase {:?})", d.setup.phase);
        // The window open, one set-up link already: the next exchange's link is closed at once; and after the window.
        d.wifi.links.clear();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (_out1, _host1) = setup_link_on(&mut d, 1 << 38);
        let (authed, mut second) = test_authed(1 << 36);
        d.setup_link(authed);
        assert!(closed(&mut second) && d.wifi.links.len() == 1, "one set-up link at a time");
        d.wifi.links.clear();
        d.setup.phase = setup::Phase::Over;
        let (authed, mut late) = test_authed(1 << 37);
        d.setup_link(authed);
        assert!(closed(&mut late) && d.wifi.links.is_empty(), "none after the window");
    }

    /// A serializing driver (AccIo::Direct): a link set up over USB starts no listener beside the loop's own reads of
    /// the device (a silent USB host would stall every Wi-Fi host); ocbmd restarts into Wi-Fi mode once that host is
    /// quiet. After a set-up on a reader-only start (usb_direct, as the set-up window's start on such a driver is), Wi-Fi
    /// hosts are taken at once and no USB output is kept: a USB host's frame restarts ocbmd instead.
    #[test]
    fn on_a_serializing_driver_no_listener_runs_beside_the_loops_own_reads_of_the_device() {
        let _l = wifi_file_lock();
        let c = wifi::LinkConf::on_ap(ocbm_link::LinkKey([0x51; 32]), wifi::Band::G24, None);
        wifi::store(Some(&c), wifi::LINK_FILE).unwrap();
        let mut d = td();
        d.wifi_apply(Some(Via::Usb), None, Instant::now(), true);
        assert!(!d.wifi.on && d.wifi.listener.is_none() && d.wifi.restart_when_idle, "the listener waits for the next start");
        // A band change on trial set up so: no trial in this start (it takes no Wi-Fi host); the next start's.
        let on_trial = wifi::LinkConf::on_ap(c.key.clone(), wifi::Band::G5, Some(wifi::Band::G24));
        wifi::store(Some(&on_trial), wifi::LINK_FILE).unwrap();
        let mut d = td();
        d.wifi_apply(Some(Via::Usb), Some(c.clone()), Instant::now(), true);
        assert!(d.wifi.trial.is_none() && d.wifi.info().ends_with(",\"band_pending\":true,\"usb_only\":true}"), "on flash, not run here");
        wifi::store(Some(&c), wifi::LINK_FILE).unwrap();
        let mut d = td();
        d.wifi.usb_direct = true;
        d.wifi_apply(Some(Via::Wifi(1 << 40)), None, Instant::now(), true);
        assert!(d.wifi.on && d.wifi.usb_out.is_none() && !d.wifi.restart_when_idle, "Wi-Fi hosts at once, nothing kept for USB");
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
    }

    // ---- ADDENDUM 7: USB heard on a reader-only start whatever the Wi-Fi hosts did -----------------------------

    /// The tests that write wifi::USB_ONCE_FLAG (a reader-only start's restart for a USB host), one at a time.
    fn usb_once_lock() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A reader-only start's daemon (a driver that serializes reads and writes, Wi-Fi mode): no USB output kept, and a
    /// USB host's frame restarts ocbmd, where the tests stop at the decision (Daemon::take_box: USB_ONCE_FLAG written).
    fn td_reader_only() -> Daemon {
        let mut d = td();
        d.wifi.on = true;
        d.wifi.usb_direct = true;
        d
    }

    /// The loop's part for `within`: USB's pipe read into the reassembler and each frame to `usb_frame` (main's
    /// Kind::Acc, line for line), and the reader re-armed every `rearm` (the loop's USB_REARM). True once a USB frame
    /// made ocbmd restart for one USB-only start; false if the reader's pipe ended (the loop's usb_gone: USB unread
    /// from then on).
    fn usb_pump(
        d: &mut Daemon,
        from_host: &File,
        reader: &std::thread::JoinHandle<()>,
        rearm: Duration,
        within: Duration,
    ) -> bool {
        let mut reasm = p::Reassembler::new();
        let (mut rbuf, mut plbuf) = (vec![0u8; p::HDR_LEN + p::MAX_PAYLOAD], vec![0u8; p::MAX_PAYLOAD]);
        let (start, mut rearmed) = (Instant::now(), Instant::now());
        let restarted = || std::path::Path::new(wifi::USB_ONCE_FLAG).exists();
        while start.elapsed() < within && !restarted() {
            if rearmed.elapsed() >= rearm {
                rearmed = Instant::now();
                usb_rearm(reader);
            }
            let mut src = from_host;
            match src.read(&mut rbuf) {
                Ok(0) => return false,
                Ok(n) => {
                    reasm.push(&rbuf[..n]);
                    while let Some((ch, flags, len)) = reasm.next(&mut plbuf) {
                        d.usb_frame(ch, flags, &plbuf[..len], Instant::now());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => panic!("USB's pipe: {e}"),
            }
        }
        restarted()
    }

    /// The USB host's HELLO as the bytes it puts on the cable.
    fn usb_hello(inst: u32) -> Vec<u8> {
        let mut f = Vec::new();
        p::frame_into(&mut f, p::CH_CTRL, p::F_SOM | p::F_EOM, 0, &hello(inst, b""));
        f
    }

    /// The reader ends once the loop's end of its pipe has gone (only at ocbmd's exit there): re-armed, it looks.
    fn reader_ends_with_its_pipe(from_host: File, reader: std::thread::JoinHandle<()>) {
        drop(from_host);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !reader.is_finished() && Instant::now() < deadline {
            usb_rearm(&reader);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(reader.is_finished(), "the reader ends with the loop's end of its pipe");
    }

    /// ADDENDUM 7's bench (24 Nov): a Wi-Fi host holds the box and leaves by CT_STOP, another holds it and leaves by a
    /// dead link (its writer's send failed), then a USB host speaks, and nothing ever answered it. ocbmd's own gate
    /// takes USB after both (the tests above, and this one); what failed was the reader-only start's one read of the
    /// device, parked since ocbmd's start, which the driver never completed. The fake: a pipe whose reader sees
    /// nothing, ever (that read), and the device opened again, where the host's bytes land. Before the re-arm, they
    /// were never read.
    #[test]
    fn a_usb_host_is_heard_after_wifi_hosts_left_though_the_read_parked_before_them_never_completes() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let (stale, stale_w) = cloexec_pipe().unwrap(); // nothing is ever written to it: the read the driver keeps
        let (fresh, host) = cloexec_pipe().unwrap();
        let _fresh = fresh.try_clone().unwrap(); // the host's bytes always land, read or not
        let (from_host, reader) = start_acc_reader(stale, move || fresh.try_clone()).unwrap();
        let mut d = td_reader_only();
        let t = Instant::now();
        // A Wi-Fi host holds the box and leaves by CT_STOP; its link then ends.
        let (l1, _o1, _h1) = wifi::test_link(1);
        d.wifi.links.push(l1);
        assert_eq!(d.admit(Via::Wifi(1), p::CH_CTRL, &hello(0x0100_0001, b""), t), Admit::Take);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0100_0001, b""));
        assert_eq!(d.admit(Via::Wifi(1), p::CH_CTRL, &[p::CT_STOP], t), Admit::Take);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        d.link_lost(0);
        assert_eq!(d.wifi.via, None, "a host that stopped holds nothing");
        // Another holds it and leaves by a dead link: its writer is gone, the box's next send fails (the bench's "send
        // failed: Broken pipe"), and the loop drops the link.
        let (l2, o2, _h2) = wifi::test_link(2);
        d.wifi.links.push(l2);
        assert_eq!(d.admit(Via::Wifi(2), p::CH_CTRL, &hello(0x0200_0002, b""), t), Admit::Take);
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0200_0002, b""));
        drop(o2);
        d.drain();
        d.link_lost(0);
        assert_eq!(d.wifi.via, None, "a host whose link died holds nothing");
        // The USB host speaks: heard within the re-arm (the loop's every USB_REARM; here every 200 ms).
        (&host).write_all(&usb_hello(0x05b0_0001)).unwrap();
        assert!(
            usb_pump(&mut d, &from_host, &reader, Duration::from_millis(200), Duration::from_secs(5)),
            "the USB host's HELLO restarts ocbmd for one USB-only start"
        );
        assert!(wifi::take_usb_once());
        reader_ends_with_its_pipe(from_host, reader);
        drop(stale_w);
    }

    /// USB always wins (decision B), also while a Wi-Fi host holds the box, and after a read of the device that ended
    /// (a gadget torn down or reset: EIO, ENODEV, or here an end of stream): the device is opened again a second
    /// later. Before, the loop read the pipe's end as "USB gone" and left USB unread until the box was idle.
    #[test]
    fn a_usb_host_takes_the_box_from_a_wifi_holder_after_the_read_of_the_device_ended() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let (gone, gone_w) = cloexec_pipe().unwrap();
        drop(gone_w); // the gadget went: that read ends at once
        let (fresh, host) = cloexec_pipe().unwrap();
        let _fresh = fresh.try_clone().unwrap(); // the host's bytes always land, read or not
        let (from_host, reader) = start_acc_reader(gone, move || fresh.try_clone()).unwrap();
        let mut d = td_reader_only();
        let (l, _o, _h) = wifi::test_link(3);
        d.wifi.links.push(l);
        assert_eq!(d.admit(Via::Wifi(3), p::CH_CTRL, &hello(0x0300_0003, b""), Instant::now()), Admit::Take);
        assert_eq!(d.wifi.via, Some(Via::Wifi(3)));
        (&host).write_all(&usb_hello(0x05b0_0002)).unwrap();
        assert!(
            usb_pump(&mut d, &from_host, &reader, USB_REARM, Duration::from_secs(5)),
            "the USB host's HELLO restarts ocbmd for one USB-only start, a Wi-Fi host holding the box or not"
        );
        assert!(wifi::take_usb_once());
        reader_ends_with_its_pipe(from_host, reader);
    }

    // ---- 1 Dec 2026: a reader-only start takes a USB host at its HELLO, or at frames that keep coming --------------

    /// Has a reader-only start decided to restart for one USB-only start (Daemon::take_box: USB_ONCE_FLAG written)?
    fn usb_once_set() -> bool {
        std::path::Path::new(wifi::USB_ONCE_FLAG).exists()
    }

    /// Frames a USB host sends that are no HELLO: a heartbeat, a CT_STOP and a MGMT request.
    fn no_hellos() -> [(u16, Vec<u8>); 3] {
        [(p::CH_CTRL, vec![p::CT_HEARTBEAT]), (p::CH_CTRL, vec![p::CT_STOP]), (p::CH_MGMT, vec![p::MGMT_GET_INFO])]
    }

    /// (a) On a reader-only start a CT_HEARTBEAT, a CT_STOP or a MGMT request on USB is no host's: alone or together,
    /// each is set aside (not handled: nothing answered, no host frame noted) and nothing restarts. A host's HELLO
    /// restarts ocbmd for one USB-only start.
    #[test]
    fn on_a_reader_only_start_a_heartbeat_stop_or_mgmt_frame_is_set_aside_and_a_hello_restarts() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let mut d = td_reader_only();
        let t0 = Instant::now();
        // Each alone, more than USB_LIVE_GAP apart (a run of its own each), then the three at once.
        for (i, (ch, pl)) in no_hellos().iter().enumerate() {
            d.usb_frame(*ch, p::F_SOM | p::F_EOM, pl, t0 + (wifi::USB_LIVE_GAP + Duration::from_secs(1)) * i as u32);
            assert!(!usb_once_set(), "frame {i} alone: no restart");
        }
        let t1 = t0 + Duration::from_secs(60);
        for (ch, pl) in no_hellos() {
            d.usb_frame(ch, p::F_SOM | p::F_EOM, &pl, t1);
        }
        assert!(!usb_once_set(), "the three together: no restart");
        assert_eq!(d.wifi.usb_aside, 6, "all six set aside");
        assert!(sent(&mut d).is_empty() && sent_lo(&mut d).is_empty(), "nothing answered: none was handled");
        assert!(d.last_frame.is_none() && d.wifi.via.is_none(), "no host frame noted, nobody holds the box");
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x05b0_0003, b""), t1 + Duration::from_secs(1));
        assert!(wifi::take_usb_once(), "a host's HELLO restarts ocbmd for one USB-only start");
    }

    /// (b) The 1 Dec 2026 bench as a test. Back to Wi-Fi hosts after a USB host's CT_STOP and 10 s of quiet, the
    /// reader-only start's first read of the device failed ("USB's read ended (read failed: Resource temporarily
    /// unavailable (os error 11))"), and the device opened again handed it a frame left over from before: the start
    /// went straight back to USB only, three times, and TCP 7020 never stayed open. The fake: an empty O_NONBLOCK
    /// pipe whose write end stays open (EAGAIN at once), then a pipe already holding a CT_STOP and a heartbeat (the last
    /// host's sequence numbers). Both are set aside and nothing restarts within 3 s; then a host's HELLO restarts it.
    #[test]
    fn leftover_frames_after_a_failed_read_are_set_aside_and_a_hello_still_restarts() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let (empty, _empty_w) = cloexec_pipe().unwrap(); // its write end kept open: no end of stream, EAGAIN
        set_nonblocking(&empty);
        let (fresh, host) = cloexec_pipe().unwrap();
        let _fresh = fresh.try_clone().unwrap(); // the host's bytes always land, read or not
        let mut kept = Vec::new();
        p::frame_into(&mut kept, p::CH_CTRL, p::F_SOM | p::F_EOM, 811, &[p::CT_STOP]);
        p::frame_into(&mut kept, p::CH_CTRL, p::F_SOM | p::F_EOM, 812, &[p::CT_HEARTBEAT]);
        (&host).write_all(&kept).unwrap();
        let (from_host, reader) = start_acc_reader(empty, move || fresh.try_clone()).unwrap();
        let mut d = td_reader_only();
        assert!(!usb_pump(&mut d, &from_host, &reader, USB_REARM, Duration::from_secs(3)), "no restart within 3 s");
        assert_eq!(d.wifi.usb_aside, 2, "the kept CT_STOP and heartbeat were read, and set aside");
        (&host).write_all(&usb_hello(0x05b0_0004)).unwrap();
        assert!(usb_pump(&mut d, &from_host, &reader, USB_REARM, Duration::from_secs(5)), "a host's HELLO restarts it");
        assert!(wifi::take_usb_once());
        reader_ends_with_its_pipe(from_host, reader);
    }

    /// usb_listen's word after a read that failed: the first whole frame header to follow, across reads and past bytes
    /// that are none, by its channel and sequence number; at most a header's worth kept while none has come.
    #[test]
    fn the_first_frame_header_after_a_failed_read_is_found_across_reads() {
        let mut f = Vec::new();
        p::frame_into(&mut f, p::CH_MGMT, p::F_SOM | p::F_EOM, 812, &[p::MGMT_GET_INFO]);
        let mut seen = Vec::new();
        assert_eq!(first_header(&mut seen, &[0x55; 40]), None, "no header in these");
        assert_eq!(seen.len(), p::HDR_LEN - 1, "a header's worth at most kept");
        assert_eq!(first_header(&mut seen, &f[..7]), None, "half a header");
        assert_eq!(first_header(&mut seen, &f[7..]), Some((p::CH_MGMT, 812)), "its other half in the next read");
    }

    /// (c) A reader-only start that offers the set-up network (M3 on a driver that serializes reads and writes, main's
    /// `setup_on`: no link yet, so no Wi-Fi host either): a heartbeat on USB, or a leftover CT_STOP, is no host speaking.
    /// The window, its set-up link and its network stay, and nothing restarts. A host's HELLO ends the window and its
    /// link and restarts ocbmd for one USB-only start, as any USB frame did before. (A start on the relay threads still
    /// ends its window at any USB frame: a_usb_frame_ends_the_set_up_window_and_its_links_and_is_taken.)
    #[test]
    fn a_reader_only_starts_set_up_window_survives_a_heartbeat_and_ends_at_a_hello() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let mut d = td();
        d.wifi.usb_direct = true;
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (_out, mut host) = setup_link_on(&mut d, 1 << 44);
        let t = Instant::now();
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], t);
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP], t + Duration::from_millis(500));
        assert!(matches!(d.setup.phase, setup::Phase::Offered(_)), "the window goes on: {:?}", d.setup.phase);
        assert!(!d.wifi.links[0].is_closed() && !usb_once_set(), "its set-up link too, and nothing restarts");
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x05b0_0005, b""), t + Duration::from_secs(1));
        assert_eq!(d.setup.phase, setup::Phase::Over, "a host's HELLO ends the window");
        assert!(closed(&mut host), "and its set-up link");
        assert!(wifi::take_usb_once(), "and restarts ocbmd for one USB-only start");
    }

    /// (e) A host whose session outlived an ocbmd relaunch (the supervisor's L2 restart, a respawn) beats on at 1 Hz
    /// with no HELLO: its beats restart ocbmd once they have kept coming USB_LIVE_FOR, at the fourth beat 3 s on, and
    /// not before. The USB-only start then answers a beat with SEV_HOST_GONE, and the host SUBSCRIBEs again.
    #[test]
    fn a_1_hz_heartbeat_with_no_hello_restarts_after_about_3_s_and_not_before() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let mut d = td_reader_only();
        let t0 = Instant::now();
        let beat = |d: &mut Daemon, s: u64| {
            d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], t0 + Duration::from_secs(s));
        };
        for s in 0..3 {
            beat(&mut d, s);
            assert!(!usb_once_set(), "the beat at {s} s: not yet");
        }
        beat(&mut d, 3);
        assert!(wifi::take_usb_once(), "the beat at 3 s: a live host; ocbmd restarts for one USB-only start");
        // That start (no usb_direct, the link stored): the host's next beat is answered.
        let mut d = td_usb_only(Instant::now());
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], Instant::now());
        assert!(
            sent(&mut d).iter().any(|(_, _, pl)| pl[..] == [p::CT_SESSION_EVENT, p::SEV_HOST_GONE]),
            "SEV_HOST_GONE: the host SUBSCRIBEs again"
        );
    }

    /// (f) A burst of leftover frames within 1 s (heartbeats, a CT_STOP, a touch, a MGMT request), then silence: never
    /// a restart, however long the start runs on.
    #[test]
    fn a_burst_of_leftover_frames_then_silence_never_restarts() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let mut d = td_reader_only();
        let t0 = Instant::now();
        let mut kinds = no_hellos().to_vec();
        kinds.push((p::CH_INPUT, vec![0; 12]));
        for i in 0..10u32 {
            let (ch, pl) = &kinds[i as usize % kinds.len()];
            d.usb_frame(*ch, p::F_SOM | p::F_EOM, pl, t0 + Duration::from_millis(100) * i);
        }
        for s in [1, 5, 60, 3600] {
            d.wifi_tick(t0 + Duration::from_secs(s), true);
        }
        assert!(!usb_once_set(), "no restart");
        assert_eq!(d.wifi.usb_aside, 10, "all ten set aside");
    }

    /// (g) Two bursts more than USB_LIVE_GAP apart do not add up to a live host, though together they span more than
    /// USB_LIVE_FOR: a host's beat is frames that keep coming, not frames now and then.
    #[test]
    fn two_bursts_more_than_2_s_apart_are_no_live_host() {
        let _once = usb_once_lock();
        let _ = std::fs::remove_file(wifi::USB_ONCE_FLAG);
        let mut d = td_reader_only();
        let t0 = Instant::now();
        for ms in [0, 400, 800, 1_000, 3_100, 3_500, 3_900, 4_300] {
            d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], t0 + Duration::from_millis(ms));
        }
        assert!(!usb_once_set(), "2.1 s between the bursts: two runs, no restart");
        let run = d.wifi.usb_run.map(|r| (r.frames, r.first));
        assert_eq!(run, Some((4, t0 + Duration::from_millis(3_100))), "the second burst a run of its own");
    }

    // ---- 30 Nov 2026: a USB-only start goes back to Wi-Fi hosts once its USB host has left --------------------------

    /// The tests that write or read wifi::BACK_AFTER_STOP_FLAG (the exits after a USB host's CT_STOP), one at a time.
    fn back_after_stop_lock() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A USB-only start's daemon (main: a USB host took the box on a serializing driver, a link stored): no Wi-Fi side,
    /// and its USB host away from `t` until its HELLO or SUBSCRIBE (wifi::Side::back).
    fn td_usb_only(t: Instant) -> Daemon {
        let mut d = td();
        d.wifi.conf = Some(wifi::LinkConf::on_ap(ocbm_link::LinkKey([0x52; 32]), wifi::Band::G24, None));
        d.wifi.back = Some(t);
        d
    }

    /// The truck, 30 Nov: Carlink fell back to USB, the adapter went USB only, Carlink's CT_STOP left it there ("14 s
    /// of silence", no restart) and every Wi-Fi try was refused for the rest of the boot. Now: once its USB host has
    /// said CT_STOP, HOLD_SILENCE with no USB frame (a frame after it starts the time again) and no host's session
    /// takes the box back to Wi-Fi hosts; a start whose USB host never spoke goes back as well. The alarm that ends a
    /// read the driver keeps follows the time (here its field: the tests send no signal). After its host's CT_STOP the
    /// exit leaves the mark that keeps the next start from paging a phone (the owner's decision, 30 Nov); with no host
    /// in the start, none.
    #[test]
    fn a_usb_only_start_goes_back_to_wifi_hosts_once_its_usb_host_has_left_and_usb_is_quiet() {
        let _flag = presence_flag_lock();
        let _mark = back_after_stop_lock();
        let _ = std::fs::remove_file(wifi::BACK_AFTER_STOP_FLAG);
        let t0 = Instant::now();
        let mut d = td_usb_only(t0);
        assert_eq!(d.back_at(), Some(t0 + wifi::HOLD_SILENCE), "no host yet: from the start");
        d.wifi_tick(t0 + wifi::HOLD_SILENCE - Duration::from_millis(1), true);
        assert!(d.wifi.back.is_some(), "not before");
        assert_eq!(d.wifi.wake, Some(t0 + wifi::HOLD_SILENCE), "the alarm set for it");
        d.wifi_tick(t0 + wifi::HOLD_SILENCE, true);
        assert!(d.wifi.back.is_none(), "back to Wi-Fi hosts (the tests stop at the decision)");
        assert!(!wifi::take_back_after_stop(), "no host ended a session here: the next start's own session runs");
        // A host's session, then its CT_STOP.
        let mut d = td_usb_only(Instant::now());
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0700_0001, b""), Instant::now());
        subscribe(&mut d, b"cfg: usb\n");
        assert!(d.present && d.back_at().is_none());
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        let stop = d.wifi.back.expect("its CT_STOP: away from now");
        assert!(!d.present && d.back_at() == Some(stop + wifi::HOLD_SILENCE));
        d.wifi_tick(stop + Duration::from_secs(1), true);
        assert_eq!(d.wifi.wake, Some(stop + wifi::HOLD_SILENCE));
        // A USB frame after it (a late beat): the quiet time runs from it.
        d.last_frame = Some(stop + Duration::from_secs(5));
        d.wifi_tick(stop + Duration::from_secs(14), true);
        assert!(d.wifi.back.is_some() && d.wifi.wake == Some(stop + Duration::from_secs(15)), "the alarm moved with it");
        assert!(!std::path::Path::new(wifi::BACK_AFTER_STOP_FLAG).exists(), "no mark before the exit");
        d.wifi_tick(stop + Duration::from_secs(15), true);
        assert!(d.wifi.back.is_none(), "back");
        assert!(wifi::take_back_after_stop(), "after its CT_STOP: the next start begins no session without a host");
        assert!(!wifi::take_back_after_stop(), "taken once");
        let _ = std::fs::remove_file(CARPLAY_CFG_FILE);
    }

    /// A link set up over USB on such a driver restarts ocbmd once its USB host is quiet (restart_when_idle), which
    /// after that host's CT_STOP comes before the return: the same mark, so the start it restarts into pages no phone
    /// either. A host whose heartbeat stopped (no CT_STOP) ended nothing on purpose: no mark.
    #[test]
    fn a_link_set_up_over_usb_restarts_after_its_hosts_ct_stop_with_the_same_mark() {
        let _flag = presence_flag_lock();
        let _mark = back_after_stop_lock();
        let _ = std::fs::remove_file(wifi::BACK_AFTER_STOP_FLAG);
        // A plain USB start (no link at its start) whose host set the link up over USB: Wi-Fi hosts from the next start.
        let usb_set_up = || {
            let mut d = td();
            d.wifi.conf = Some(wifi::LinkConf::on_ap(ocbm_link::LinkKey([0x53; 32]), wifi::Band::G24, None));
            d.wifi.restart_when_idle = true;
            d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0700_0003, b""), Instant::now());
            subscribe(&mut d, b"cfg: usb\n");
            d
        };
        let mut d = usb_set_up();
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        let stop = d.wifi.back.expect("its CT_STOP");
        d.last_frame = Some(stop);
        d.wifi_tick(stop + wifi::HOLD_SILENCE - Duration::from_millis(1), true);
        assert!(!std::path::Path::new(wifi::BACK_AFTER_STOP_FLAG).exists(), "not before");
        d.wifi_tick(stop + wifi::HOLD_SILENCE, true);
        assert!(wifi::take_back_after_stop(), "the restart after its CT_STOP: the next start pages no phone");
        // Its heartbeat stopped instead.
        let mut d = usb_set_up();
        d.go_idle(true);
        let t = Instant::now();
        d.last_frame = Some(t);
        d.wifi_tick(t + wifi::HOLD_SILENCE, true);
        assert!(!d.present && !wifi::take_back_after_stop(), "no CT_STOP: the next start's own session runs");
        let _ = std::fs::remove_file(CARPLAY_CFG_FILE);
    }

    /// The start ocbmd goes back to after its USB host's CT_STOP (the mark taken) begins no session without a host: no
    /// presence, no parked mark, no phone paged, and the boot's M2 not spent. A host's SUBSCRIBE then starts its own
    /// session, as with M2 switched off, and its CT_STOP ends it at once (no hold). Any other start in Wi-Fi mode begins
    /// the adapter's own session as at power-up; a start not in Wi-Fi mode, none.
    #[test]
    fn the_start_after_a_usb_hosts_ct_stop_pages_no_phone_until_a_host_comes() {
        let _flag = presence_flag_lock();
        let _ = std::fs::remove_file(SELF_OVER_FILE);
        std::fs::write(SESSION_CFG_FILE, b"cfg: kept\n").unwrap();
        let parked = || std::path::Path::new(wifi::PARKED_FLAG).exists();
        wifi::set_parked(false);
        let mut d = td_wifi();
        d.self_session_at_start(true, Instant::now());
        assert!(!d.present && d.selfs.is_none() && !parked(), "no session without a host: no phone paged");
        assert!(self_start_wanted(), "the boot's own session not spent: a later start's runs");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x2200_0003, b""));
        subscribe(&mut d, b"cfg: kept\n");
        assert!(d.present && d.subscribed && d.selfs.is_none(), "the host's own session");
        assert_eq!(std::fs::read_to_string(HOST_PRESENT_FLAG).unwrap().trim(), "1", "the supervisor's session start");
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(!d.present && d.selfs.is_none(), "its CT_STOP ends it at once");
        // Any other Wi-Fi-mode start: the adapter's own session, as at power-up.
        let mut d = td_wifi();
        d.self_session_at_start(false, Instant::now());
        assert!(d.present && d.selfs.is_some() && parked(), "M2 as before");
        wifi::set_parked(false);
        // Not in Wi-Fi mode (no link, a USB-only start): none either way.
        let mut d = td();
        d.self_session_at_start(false, Instant::now());
        assert!(!d.present && d.selfs.is_none());
        let _ = std::fs::remove_file(SESSION_CFG_FILE);
        let _ = std::fs::remove_file(CARPLAY_CFG_FILE);
    }

    /// Never while a USB host is there: from its HELLO (or SUBSCRIBE) the start stays USB only, session or not, silent
    /// or not (heartbeats are frames; a silence past the grace is the heartbeat watchdog's, and its host GONE sends
    /// nothing back), until its CT_STOP; nor while a session's re-arm is pending; never in Wi-Fi mode or with no link.
    /// The alarm is cancelled at the HELLO, so it never lands in a session's reads.
    #[test]
    fn a_usb_host_that_is_there_keeps_a_usb_only_start_whatever_its_silence() {
        let _flag = presence_flag_lock();
        let t0 = Instant::now();
        let mut d = td_usb_only(t0);
        d.wifi_tick(t0, true);
        assert!(d.wifi.wake.is_some());
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &hello(0x0700_0002, b""), t0);
        assert!(d.wifi.back.is_none() && d.back_at().is_none(), "a HELLO: USB holds this start");
        d.wifi_tick(t0, true);
        assert_eq!(d.wifi.wake, None, "the alarm cancelled");
        d.wifi_tick(t0 + Duration::from_secs(3600), true);
        assert!(d.wifi.back.is_none(), "a host that spoke and went silent (a console, `ocbm-host info`): no restart");
        subscribe(&mut d, b"cfg: usb\n");
        d.go_idle(true); // its heartbeats stopped past the grace
        d.wifi_tick(t0 + Duration::from_secs(3600), true);
        assert!(d.wifi.back.is_none() && !d.present, "the watchdog's GONE sends nothing back");
        // Its CT_STOP, then a host's SUBSCRIBE with no HELLO (one subscribed to the ocbmd before, heartbeating on): it
        // is there as one with a HELLO is.
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(d.wifi.back.is_some());
        subscribe(&mut d, b"cfg: usb\n");
        assert!(d.present && d.wifi.back.is_none() && d.back_at().is_none(), "a session: never");
        // A session up, or its re-arm pending: never, whatever the time says.
        d.wifi.back = Some(t0);
        assert_eq!(d.back_at(), None, "presence");
        d.present = false;
        d.rearm_deadline = Some(t0);
        assert_eq!(d.back_at(), None, "a re-arm pending");
        d.rearm_deadline = None;
        assert!(d.back_at().is_some());
        // Wi-Fi mode, or no link: a CT_STOP sends nothing back.
        let mut d = td_wifi();
        d.wifi.conf = Some(wifi::LinkConf::on_ap(ocbm_link::LinkKey([0x52; 32]), wifi::Band::G24, None));
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(d.wifi.back.is_none() && d.back_at().is_none(), "Wi-Fi mode");
        d.wifi.on = false;
        d.wifi.conf = None;
        d.handle(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_STOP]);
        assert!(d.wifi.back.is_none(), "no link: the USB daemon of 2.7.1");
        d.wifi.back = Some(t0);
        assert_eq!(d.back_at(), None, "  and nothing to go back to");
        let _ = std::fs::remove_file(CARPLAY_CFG_FILE);
    }

    /// MGMT_INFO's `wifi_link` says which: `usb_only` last, true in a USB-only start, false in Wi-Fi mode, and no such
    /// key with no link (round 1's object, byte for byte).
    #[test]
    fn mgmt_info_says_usb_only_with_a_link_and_nothing_without_one() {
        let mut d = td_usb_only(Instant::now());
        assert!(d.wifi.info().ends_with(",\"band_pending\":false,\"usb_only\":true}"), "{}", d.wifi.info());
        assert!(d.box_info_json().contains(",\"usb_only\":true}}"), "the last key of the last object");
        d.wifi.conf = Some(wifi::LinkConf::on_hotspot(ocbm_link::LinkKey([0x52; 32]), "net", &"cd".repeat(32)));
        assert!(d.wifi.info().starts_with("{\"mode\":\"hotspot\"") && d.wifi.info().ends_with(",\"usb_only\":true}"));
        d.wifi.on = true;
        assert!(d.wifi.info().ends_with(",\"usb_only\":false}"), "Wi-Fi mode: {}", d.wifi.info());
        d.wifi.on = false;
        d.wifi.conf = None;
        assert!(d.wifi.info().starts_with("{\"mode\":\"off\"") && !d.wifi.info().contains("usb_only"), "{}", d.wifi.info());
    }

    /// The set-up code's digits as the armed btd would read them, None with no file.
    fn code_up() -> Option<String> {
        std::fs::read_to_string(setup::CODE_FILE).ok().map(|t| t.trim().to_string())
    }

    /// The window open, and a set-up link `id` whose exchange gave the note's fixed points (its code: 2092).
    fn setup_session(d: &mut Daemon, id: u64) -> (File, TcpStream) {
        let (_, host_pub) = ocbm_link::setup_keypair_from(&[0x11; 32]).unwrap();
        let (_, box_pub) = ocbm_link::setup_keypair_from(&[0x22; 32]).unwrap();
        d.setup.transcripts.lock().unwrap().push((id, ocbm_link::Transcript { host_pub, box_pub }));
        setup_link_on(d, id)
    }

    /// ADDENDUM 5: the code goes on the adapter's Bluetooth only once the set-up link's first record has opened (the
    /// head unit holds the exchange's keys), stays while the session runs, and comes off when it ends: here its link
    /// dying; a USB host speaking, the ACK's apply and the abuse limit take it off too (below). Nothing on flash.
    #[test]
    fn a_set_up_code_goes_on_bluetooth_at_the_first_record_and_off_when_the_session_ends() {
        let _c = setup::code_file_lock();
        let _ = std::fs::remove_file(setup::CODE_FILE);
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (_out, _host) = setup_session(&mut d, 1 << 41);
        let t = d.wifi.links[0].since;
        d.wifi_tick(t + Duration::from_millis(500), false);
        assert_eq!((d.setup.code_for, code_up()), (None, None), "no record yet: no code");
        wifi::test_opened(&d.wifi.links[0]);
        d.wifi_tick(t + Duration::from_secs(1), false);
        assert_eq!(d.setup.code_for, Some(1 << 41));
        assert_eq!(code_up().as_deref(), Some("2092"), "the transcript's code, for the armed btd");
        d.wifi_tick(t + Duration::from_secs(170), false);
        assert_eq!(code_up().as_deref(), Some("2092"), "up while the session runs, past the old 60 s");
        d.link_lost(0);
        assert_eq!((d.setup.code_for, code_up()), (None, None), "the session over: the normal name back");
        assert_eq!(d.setup.failed, 1, "it showed a code and set nothing up");
        assert!(d.setup.active(), "the window goes on for the next client");
        // A USB host speaking ends the next session's code at once, and the window.
        let (_out, _host) = setup_session(&mut d, 1 << 42);
        wifi::test_opened(&d.wifi.links[0]);
        d.wifi_tick(Instant::now(), false);
        assert_eq!(code_up().as_deref(), Some("2092"));
        d.usb_frame(p::CH_CTRL, p::F_SOM | p::F_EOM, &[p::CT_HEARTBEAT], Instant::now());
        assert_eq!((d.setup.code_for, code_up(), &d.setup.phase), (None, None, &setup::Phase::Over));
        d.link_lost(0);
        assert_eq!(d.setup.failed, 1, "a session the window's end cut is no failed one");
    }

    /// The set-up session's MGMT_WIFI_LINK stored and applied: the code comes off with the window, and that session is
    /// no failed one.
    #[test]
    fn a_set_up_that_is_done_takes_its_code_off_and_counts_no_failure() {
        let _l = wifi_file_lock();
        let _c = setup::code_file_lock();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        ap_named();
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (_out, _host) = setup_session(&mut d, 1 << 43);
        wifi::test_opened(&d.wifi.links[0]);
        d.wifi_tick(Instant::now(), false);
        assert_eq!(code_up().as_deref(), Some("2092"));
        assert!(d.link_frame(0, p::CH_MGMT, p::F_SOM | p::F_EOM, &v2(0x43, 0x02), Instant::now()));
        let (at, _, _) = d.wifi.pending.clone().unwrap();
        d.wifi_tick(at, false);
        assert_eq!((d.setup.code_for, code_up(), &d.setup.phase), (None, None, &setup::Phase::Over), "done: off with the window");
        d.link_lost(0);
        assert_eq!(d.setup.failed, 0);
        d.wifi.stop();
        let _ = std::fs::remove_file(wifi::LINK_FILE);
        let _ = std::fs::remove_dir_all(wifi::AP_ROOT);
    }

    /// A set-up link whose first record has not opened 6 s after its exchange is closed (bytes but no record: no
    /// Carlink, which keeps alive after 1 s), no code shown and no failure counted; one that opened keeps its 180 s.
    /// 6 s, the link's dead rule's figure (3 s before 1 Dec 2026): 5.6 s with no record keeps it.
    #[test]
    fn a_set_up_link_with_no_record_in_six_seconds_is_closed_and_shows_nothing() {
        let _c = setup::code_file_lock();
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        let (_out, mut host) = setup_session(&mut d, 1 << 44);
        let t = d.wifi.links[0].since;
        assert_eq!(setup::FIRST_RECORD_WITHIN, Duration::from_secs(6));
        d.wifi_tick(t + Duration::from_millis(5_600), false);
        host.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut b = [0u8; 16];
        assert!(matches!(host.read(&mut b), Err(_)), "still open 5.6 s on");
        d.wifi_tick(t + setup::FIRST_RECORD_WITHIN - Duration::from_millis(100), false);
        assert!(matches!(host.read(&mut b), Err(_)), "still open within its 6 s");
        d.wifi_tick(t + setup::FIRST_RECORD_WITHIN, false);
        assert!(closed(&mut host), "no record in 6 s: closed");
        assert_eq!(d.setup.code_for, None);
        d.link_lost(0);
        assert_eq!((d.setup.failed, code_up()), (0, None), "it never showed a code");
    }

    /// The abuse limit: the fifth session in one window that showed a code and set nothing up closes the set-up network,
    /// and no ocbmd offers it again before the next power-up.
    #[test]
    fn five_sessions_that_showed_a_code_and_set_nothing_up_close_the_set_up_network_until_the_next_power_up() {
        let _c = setup::code_file_lock();
        let _ = std::fs::remove_file(setup::CLOSED_FOR_BOOT);
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(Instant::now() + setup::WINDOW);
        for n in 1..=setup::FAILED_LIMIT {
            let (_out, _host) = setup_session(&mut d, (1 << 45) + u64::from(n));
            wifi::test_opened(&d.wifi.links[0]);
            d.wifi_tick(Instant::now(), false);
            assert!(code_up().is_some(), "session {n}: its code (a second handshake replaces the first's)");
            d.link_lost(0);
            assert_eq!(d.setup.failed, n);
            assert_eq!(d.setup.active(), n < setup::FAILED_LIMIT, "after session {n}");
        }
        assert_eq!((&d.setup.phase, code_up()), (&setup::Phase::Over, None));
        assert!(std::path::Path::new(setup::CLOSED_FOR_BOOT).exists(), "kept for this power-up (tmpfs)");
        assert!(!setup::wanted(), "no window again before the next power-up");
        let _ = std::fs::remove_file(setup::CLOSED_FOR_BOOT);
    }

    /// The 10 minutes over with a session in progress: no new client, but the set-up network stays until that session
    /// ends (within its own 180 s), then goes. With none in progress it goes at once.
    #[test]
    fn a_session_in_progress_at_the_window_s_end_may_finish_then_the_network_goes() {
        let _c = setup::code_file_lock();
        let mut d = td();
        let due = Instant::now();
        d.setup.phase = setup::Phase::Offered(due);
        let (_out, mut host) = setup_session(&mut d, 1 << 46);
        wifi::test_opened(&d.wifi.links[0]);
        d.wifi_tick(due, false);
        d.setup_tick(due);
        assert_eq!(d.setup.phase, setup::Phase::Finishing);
        assert!(d.setup.up() && !d.setup.active(), "up for the session, taking no one new");
        host.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut b = [0u8; 16];
        assert!(matches!(host.read(&mut b), Err(_)), "the session goes on");
        assert_eq!(code_up().as_deref(), Some("2092"), "its code stays up");
        let (authed, mut late) = test_authed(1 << 47);
        d.setup_link(authed);
        assert!(closed(&mut late), "no new set-up link after the 10 minutes");
        d.link_lost(0);
        assert_eq!((&d.setup.phase, code_up()), (&setup::Phase::Over, None), "its end takes the network down");
        let mut d = td();
        d.setup.phase = setup::Phase::Offered(due);
        d.setup_tick(due);
        assert_eq!(d.setup.phase, setup::Phase::Over, "nothing in progress: down at once");
    }

    /// A finished exchange as the listener hands it over, and the host's end of its socket.
    fn test_authed(id: u64) -> (wifi::Authed, TcpStream) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (stream, peer) = l.accept().unwrap();
        let session = ocbm_link::Session { tx: ocbm_link::Sealer::new(&[1; 32]), rx: ocbm_link::Opener::new(&[2; 32]) };
        (wifi::Authed { id, peer, stream, session }, host)
    }
}
