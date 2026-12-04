//! btd — wireless CarPlay bring-up (ported from the carplayd PoC, iPhone-verified
//! Phase A1+A2). See `docs/wireless/00_WIRELESS_CARPLAY.md`.
//!
//! A separate process/binary, matching the project's strict-modularity rule -- a wireless-stack bug
//! must never destabilize the proven wired OCBM path. Coordinates with the wired session owner via
//! the session arbiter (`/run/proj/arbiter.sock`) so only one transport is ever an active
//! connection target: claims `wireless`, brings Bluetooth up while held, and goes quiet (not powers
//! off) the moment a wired session preempts it.
//!
//! PORT NOTE (ccpa_custom): the arbiter SERVER doesn't exist yet (the box's wired supervisor is the
//! shell `session_supervisor.sh`, not a Rust `carplayd`). Until it does, an ABSENT arbiter socket is
//! treated as "granted, standalone" so the Bluetooth layer is testable now; the real arbiter wires in
//! with the dual-transport supervisor (docs/wireless/00_WIRELESS_CARPLAY.md).
//!
//! Phase A1 = Bluetooth discoverable + Just-Works pairing + SDP. Phase A2 = the RFCOMM listener +
//! iAP2 handshake (`rfcomm.rs`/`bt_driver.rs`) through `IdentifyAccept`. Phase A3 (`wifi_handoff.rs`)
//! adds the WiFi-credential message codecs + AP hosting.

mod ap_watch;
mod arbiter_client;
mod armed;
mod av;
mod box_identity;
mod bt_bringup;
mod bt_driver;
mod control;
mod handover;
mod link_fallback;
mod mfi_local;
mod reconnect;
mod sdp_client;
mod startup;
mod wifi_handoff;

// The Bluetooth primitives live in `bt-common`. Re-exported at the crate root, so every
// `crate::hci::…` / `crate::ssp_agent::…` path in the modules above resolves to them.
pub use bt_common::{cloexec, hci, rfcomm, sdp_server, ssp_agent};

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub(crate) const HCI_DEV: &str = "hci0";
const CONTROLLER_INDEX: u16 = 0;
const RFCOMM_CHANNEL: u8 = 1; // matches the reference project's default CARPLAY_RFCOMM_CHAN
// Brand for the advertised name; the actual name is per-device (e.g. "CarLink-b0df") via
// `carplay_iap2_core::message::accessory_name` — the SAME suffix as the Wi-Fi SSID + wired iAP2 identity,
// so a box shows one distinct name on every transport (multiple boxes stop collapsing into one iOS car).
const ACCESSORY_BRAND: &str = "CarLink";
// No server binds it yet (arbiter_client falls back to standalone when the path is absent).
const ARBITER_SOCK: &str = "/run/proj/arbiter.sock";

/// `@<unix_ms> ` write-time stamp (docs/carplay/01_OCBM_PROTOCOL.md CH_LOG): the box.log tailer
/// parses this prefix and uses it instead of the millisecond it happened to READ the line at.
fn log(m: &str) {
    println!("@{} [wireless] {m}", now_ms());
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Log `/tmp/radio_caps` once at start — chipset/driver identity is exactly the "which radio is
/// this box" fact a troubleshooting session needs, and `radio_detect.sh` emits it as a flat
/// `KEY=value` file (see `ccpa/rootfs/script/radio_detect.sh`). `RADIO_WLAN_MAC` / `RADIO_BT_MAC`
/// are real MACs, so those two values are redacted — no PII in the log stream — everything else
/// (chip, fw tree, insmod lines, interface names) is not.
fn log_radio_caps() {
    match std::fs::read_to_string("/tmp/radio_caps") {
        Ok(s) => {
            let redacted: Vec<String> = s
                .lines()
                .map(|l| match l.split_once('=') {
                    Some((k, _)) if k.ends_with("_MAC") => format!("{k}=<redacted>"),
                    _ => l.to_string(),
                })
                .collect();
            log(&format!("radio_caps: {}", redacted.join("; ")));
        }
        Err(_) => log("radio_caps: absent"),
    }
}

/// Outbound counterpart of [`rfcomm_accept`], used by `reconnect` for an already-bonded phone. `limit`: round 4's limit
/// on the connect's own wait (`rfcomm::connect_to_limited`), 1.5 s by default since 2.7.1; None, 2.7.0's deadline.
fn rfcomm_connect(
    peer: [u8; 6],
    channel: u8,
    timeout_secs: i64,
    limit: Option<Duration>,
) -> std::io::Result<std::fs::File> {
    rfcomm::connect_to_limited(peer, channel, timeout_secs, limit)
}

/// One accepted RFCOMM connection and the phone's bdaddr (mgmt little-endian), or None on shutdown.
fn rfcomm_accept(
    channel: u8,
    shutdown: &AtomicBool,
) -> std::io::Result<Option<(std::fs::File, [u8; 6])>> {
    rfcomm::accept_one(channel, shutdown)
}

/// Whether radio_hal.sh's bt_on opened the controller from DOWN just before this btd started ("opened" in
/// `/tmp/.radio_bt_warm`), true for this process's first bring-up only: a later one follows a session that used it.
/// Taken once: the word is cleared as it is read, the file kept (its presence still says warm, for the reconnect
/// settle), so a later btd never skips its DOWN/UP on a stale word over a controller that is down (the Mac's review,
/// BT-4).
fn just_opened() -> bool {
    const WARM: &str = "/tmp/.radio_bt_warm";
    static FIRST: AtomicBool = AtomicBool::new(true);
    if !FIRST.swap(false, Ordering::Relaxed) {
        return false;
    }
    let opened = std::fs::read_to_string(WARM).is_ok_and(|s| s.trim() == "opened");
    if opened {
        let _ = std::fs::write(WARM, "");
    }
    opened
}

/// A session's bring-up, by how this btd came to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstBringUp<'a> {
    /// After an armed go (`armed::run`): only the step the arm left, its name the arm's.
    FromArmed(&'a str),
    /// The boot preload's handover (opt-in, `handover`): one round trip, no DOWN/UP.
    FromHandover(handover::Handover),
    /// Past the handover wait's bound ([`handover::BOUND`]): the bring-up with its DOWN/UP, whatever bt_on's word.
    Full,
    /// Today's, the default: a btd started after bt_on (no wait), or bt_on over while it waited. Its DOWN/UP unless
    /// bt_on just opened the controller (`just_opened`).
    Today,
}

/// Which bring-up a session takes (the 21 Nov review, I): from the arm's name, if any, and how the handover wait
/// ended, if this session waited (None: it did not, the default).
fn first_bring_up(from_armed: Option<&str>, waited: Option<handover::Go>) -> FirstBringUp<'_> {
    match (from_armed, waited) {
        (Some(armed_name), _) => FirstBringUp::FromArmed(armed_name),
        (None, Some(handover::Go::Handover(h))) => FirstBringUp::FromHandover(h),
        (None, Some(handover::Go::Bound)) => FirstBringUp::Full,
        (None, None | Some(handover::Go::BtOn | handover::Go::Exit)) => FirstBringUp::Today,
    }
}

/// Run one active wireless session: bring Bluetooth up discoverable, serve SSP + SDP + RFCOMM/iAP2,
/// and hold until either the arbiter preempts us (wired claimed) or SIGTERM. `arbiter` is the claim
/// connection when a real arbiter granted us; `None` in standalone mode (no arbiter server present).
/// `from_armed` is the name the armed bring-up wrote, for this btd's first session after a go
/// (`armed::run`): its controller is up already, so the session's bring-up is only the step the arm left for the go.
/// `cold_wait`: this btd started before Bluetooth was up (`handover`, a cold boot with the host waiting on the boot
/// preload), so its first session waits for the controller after the session's start and before its bring-up.
fn run_active_session(
    shutdown: &Arc<AtomicBool>,
    arbiter: Option<BufReader<UnixStream>>,
    ctrl: &Arc<control::Control>,
    session_active: &Arc<AtomicBool>,
    from_armed: Option<String>,
    cold_wait: bool,
) {
    // Per-device name derived once per session (reads the Wi-Fi MAC / SoC serial). Used for the EIR
    // Complete Local Name (what the iPhone shows) and the wireless iAP2 identify.
    startup::begin();
    // The connect timeline's AP events, for this session: hostapd's and udhcpd's lines as they land (ap_watch). It
    // ends at go-quiet below, or when this returns early.
    let ap_watch = ap_watch::start();
    // The cold boot (R3-5): the controller is the preload's until it hands it over, or the host's bt_on's until that is
    // over. Everything below starts after the wait, as in a btd started after bt_on (carplayd and the certificate read
    // off the attach's CPU; the name once the Wi-Fi interface is in); the record and the AP watch began above, so the
    // AP's enabling is seen.
    let waited = if cold_wait {
        let go = handover::wait(shutdown, HCI_DEV);
        if go == handover::Go::Exit {
            return;
        }
        log_radio_caps(); // not at the start: the preload may not have written it yet
        Some(go)
    } else {
        None
    };
    av::session_starting(); // carplayd and the MFi certificate cache, ready before the phone needs them (A2/A4)
    let accessory_name = carplay_iap2_core::message::accessory_name(ACCESSORY_BRAND);
    let up = match first_bring_up(from_armed.as_deref(), waited) {
        FirstBringUp::FromArmed(armed_name) => {
            bt_bringup::open_from_armed(HCI_DEV, &accessory_name, armed_name).inspect(|()| {
                // The connect timeline: this connect started from the armed state (`bt_armed=1`; `bt_power` is `-`).
                startup::stamp(box_common::timeline::ARMED_KEY);
            })
        }
        FirstBringUp::FromHandover(h) => {
            // Spent unread, as at an arm: the handover is this bring-up's proof of state, and a later session's
            // bring-up must never take the word bt_on writes for a btd that goes on its return.
            let _ = just_opened();
            bt_bringup::from_handover(HCI_DEV, &accessory_name, h)
        }
        FirstBringUp::Full => {
            // Past the wait's bound: nothing is known of the controller, so bt_on's word is spent unread too.
            let _ = just_opened();
            bt_bringup::bring_up(HCI_DEV, &accessory_name, false)
        }
        FirstBringUp::Today => bt_bringup::bring_up(HCI_DEV, &accessory_name, just_opened()),
    };
    if let Err(e) = up {
        log(&format!("Bluetooth bring-up failed: {e} -- retrying"));
        // Chunked so SIGTERM isn't stuck behind the full 5s retry delay.
        for _ in 0..5 {
            if shutdown.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
        return;
    }
    log(&format!(
        "Bluetooth up as \"{accessory_name}\" -- waiting for a phone or preempt (discoverable only while pairing is open)"
    ));
    startup::mark("bt_up");
    startup::stamp("bt_up");

    let ssp_shutdown = Arc::new(AtomicBool::new(false));
    let t = ssp_shutdown.clone();
    // The head unit's Numeric-Comparison yes/no. Owned by the PROCESS-lifetime `Control` (the
    // control port is bound before the claim loop), cloned into each session's agent thread.
    let pair_answer = ctrl.pair_answer();
    // The pairing window ("Add phone" in the app), also process-lifetime (security plan H1).
    let pair_window = ctrl.pair_window();
    let ssp_handle = thread::spawn(move || {
        // Restart on error, like both accept loops below. `run` returns `Ok(())` on the shutdown
        // flag, so an `Err` is always a transient failure (the mgmt socket right after bring_up's
        // DOWN->UP cycle, say) -- and standalone mode holds this session until SIGTERM, so a thread
        // that exits leaves the box discoverable but unable to pair for the rest of the session.
        while !t.load(Ordering::Relaxed) {
            let on_pair_rejected = || bt_driver::publish_bt_phase(ocbm_proto::BTP_PAIR_REJECTED);
            let on_bond_lost = || bt_driver::publish_bt_phase(ocbm_proto::BTP_BOND_LOST);
            match ssp_agent::run(CONTROLLER_INDEX, &t, Some(&on_pair_rejected), Some(&on_bond_lost), Some(&pair_answer), Some(&pair_window)) {
                Ok(()) => break,
                Err(e) => {
                    log(&format!("SSP agent exited: {e} -- restarting"));
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
    });

    // Required, not optional: without an SDP responder the iPhone completes Bluetooth pairing, then
    // immediately fails to find the iAP2 service over SDP and disconnects -- device-confirmed by the
    // PoC.
    let sdp_shutdown = Arc::new(AtomicBool::new(false));
    let t = sdp_shutdown.clone();
    let sdp_handle = thread::spawn(move || {
        // One SDP server, advertising the iAP2 service on RFCOMM channel 1.
        //
        // Restarted on error for the same reason as the SSP agent above: `run_services` returns
        // `Ok(())` on the shutdown flag, and without an SDP responder a paired phone disconnects.
        while !t.load(Ordering::Relaxed) {
            let services = vec![sdp_server::iap2_service(RFCOMM_CHANNEL)];
            match sdp_server::run_services(services, &t) {
                Ok(()) => break,
                Err(e) => {
                    log(&format!("SDP server exited: {e} -- restarting"));
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
    });

    // One transport is ever an active connection target at a time. `session_active` lets the
    // additive Model-B reconnect path (below) stand down whenever the accept path — or a prior
    // reconnect — already owns a live iAP2 session, so the two never fight over the phone.
    // `session_active` and `ctrl` are owned by main() and passed in — both are PROCESS-lifetime, not
    // per-session. See control::serve for why a per-session Control orphaned itself.
    // Belt and braces after an abnormal previous session: nothing should be claimed at entry.
    ctrl.set_session_peer(None);

    let rfcomm_shutdown = Arc::new(AtomicBool::new(false));
    let t = rfcomm_shutdown.clone();
    let rfcomm_name = accessory_name.clone(); // moved into the accept thread for the iAP2 identify
    let accept_active = session_active.clone();
    let accept_ctrl = ctrl.clone();
    let rfcomm_handle = thread::spawn(move || loop {
        if t.load(Ordering::Relaxed) {
            break;
        }
        match rfcomm_accept(RFCOMM_CHANNEL, &t) {
            Ok(Some((sock, peer))) => {
                // A phone switch holds the box for the phone asked for: the phone it dropped re-dials
                // at once, and taking it here would undo the switch (`Control::request_switch`).
                if !accept_ctrl.admits(peer) {
                    log(&format!(
                        "RFCOMM client {} refused -- a switch holds the box for another phone",
                        control::fmt_addr(&peer)
                    ));
                    continue;
                }
                log("RFCOMM client connected -- starting iAP2 handshake");
                startup::mark("phone");
                startup::stamp("rfcomm");
                // Claim the single-session slot ATOMICALLY (compare_exchange, not a plain store) so the
                // accept path and the Model-B reconnect path can never run two concurrent bt_driver::run
                // sessions against the same phone, and neither clobbers the other's flag. If a reconnect
                // attempt already owns the slot, drop this inbound connect and let the phone retry once the
                // live session ends.
                // `_claim` also publishes the session to the device screen and releases BOTH the
                // flag and the peer on every exit from this block.
                //
                // NB `_claim`, not `_`: `let _ = ...` drops the guard IMMEDIATELY and would release
                // the claim before the driver even starts.
                let Some(_claim) =
                    control::SessionClaim::try_claim(&accept_active, &accept_ctrl, Some(peer))
                else {
                    log("session already active (reconnect in progress) -- dropping inbound connect");
                    continue;
                };
                // The peer comes from the accept itself now (security plan H1 needs it to decide
                // who may have the Wi-Fi details), so the device screen can mark this phone's row
                // connected too. `status.active` stays what the app gates on.
                bt_driver::run(sock, &rfcomm_name, &t, Some(peer));
                log("RFCOMM session ended");
            }
            Ok(None) => break, // shutdown
            Err(e) => {
                log(&format!("RFCOMM accept error: {e} -- retrying"));
                thread::sleep(Duration::from_secs(1));
            }
        }
    });

    // Model-B accessory-initiated reconnect (docs/wireless/01_BT_AND_RADIO.md): drives a bonded phone back to CarPlay on boot
    // with no user interaction. When nothing is bonded it idles (re-checking the bond list on a slow
    // interval), so a phone paired after boot becomes reconnect-eligible without a restart (audit Fix
    // #22). Its own shutdown flag (set in the go-quiet block) stops it on preempt too, not only SIGTERM.
    let reconnect_shutdown = Arc::new(AtomicBool::new(false));
    let rc_shutdown = reconnect_shutdown.clone();
    let rc_active = session_active.clone();
    let rc_name = accessory_name.clone();
    let rc_ctrl = ctrl.clone();
    let reconnect_handle = thread::spawn(move || {
        reconnect::run(&rc_name, &rc_shutdown, &rc_active, &rc_ctrl);
    });

    // A phone switch (MGMT_SWITCH_DEVICE, `Control::request_switch`) ends the session here too, through
    // the same go-quiet teardown as a preempt: the one way out of a live session that is proven to
    // leave nothing behind. `main`'s claim loop then re-enters with a fresh session, whose reconnect
    // loop pages the phone asked for while the hold keeps every other phone out. A switched-to phone
    // whose session never reaches CarPlay is ended the same way once the hold is over (fix 6,
    // `Control::switch_stranded`), and the next session calls the other phones first. So is a session
    // whose CarPlay ended and did not come back (`Control::carplay_lost`): the next one pages that phone
    // for a fresh handoff. And so is one whose phone never reached CarPlay at all (`Control::carplay_never_reached`,
    // bench 2026-11-12): the next one calls the other phones first, then pages it again. And so is one whose phone
    // was handed the AP on the Wi-Fi link's channel and did not join it in time (`Control::link_join_missed`, the
    // hotspot mode's fallback): the teardown brings the AP up as with no link, and the next session pages that phone.
    let restart = || {
        ctrl.restart_requested()
            || ctrl.switch_stranded()
            || ctrl.carplay_lost()
            || ctrl.carplay_never_reached()
            || ctrl.link_join_missed()
    };
    match arbiter {
        Some(mut reader) => arbiter_client::wait_for_preempt(&mut reader, shutdown, &restart),
        None => {
            // Standalone: no arbiter to preempt us -- hold until SIGTERM or a switch.
            while !shutdown.load(Ordering::Relaxed) && !restart() {
                thread::sleep(Duration::from_secs(1));
            }
        }
    }

    if ctrl.take_restart() {
        log("switching phones -- ending this session so the phone asked for can connect");
    }
    log("going quiet");
    ssp_shutdown.store(true, Ordering::Relaxed);
    sdp_shutdown.store(true, Ordering::Relaxed);
    rfcomm_shutdown.store(true, Ordering::Relaxed);
    reconnect_shutdown.store(true, Ordering::Relaxed);
    // After the flags, as 2.6.0 raised them: ending the watch joins its thread (the Mac's release review, 16 Nov).
    drop(ap_watch);
    if let Err(e) = bt_bringup::go_quiet(HCI_DEV) {
        log(&format!("go_quiet failed (non-fatal): {e}"));
    }
    // Ordering is load-bearing (audit #3, a re-occurrence of the #106 leak): JOIN the RFCOMM producer
    // thread BEFORE tearing down the A/V layer. bt_driver::run can be mid-handshake handling a 0x5702
    // and call av::ensure_av_layer() (which spawns carplayd) with no abort re-check between
    // the reply write and the spawn. If we teardown_av_layer() first and THEN join, that in-flight
    // handshake re-spawns the children right after the pkill -> orphaned rx-connect advertises a dead
    // :5000 (phone keeps dialing a connection-refused receiver) and /tmp/carplay_transport sticks at
    // "wireless" (wired stays suppressed). rfcomm_shutdown was set above; accept_one + bt_driver::run
    // both observe it and return, so this join completes.
    let _ = rfcomm_handle.join();
    // Same #106 discipline as the RFCOMM accept producer: reconnect::attempt can be mid
    // bt_driver::run → av::ensure_av_layer (spawning carplayd), so it must be joined
    // BEFORE teardown_av_layer too, or an in-flight reconnect re-spawns the children right after the
    // pkill. reconnect_shutdown was set above; the loop and bt_driver::run both observe it.
    let _ = reconnect_handle.join();
    let _ = ssp_handle.join();
    let _ = sdp_handle.join();
    // Now that no producer thread can spawn them, reap the carplayd this crate started
    // (#106): a clean preempt/shutdown must not leave a dead-:5000 advertiser or a stuck transport flag.
    av::teardown_av_layer();
    // The hotspot mode's fallback (link_fallback): with the phone's session over and the A/V layer down, the station
    // stops and the AP comes up as with no link, before the claim loop's next session pages the phone.
    if link_fallback::take_due() {
        link_fallback::apply(shutdown);
    }
    // A watch still on ends with the session it began in (link_fallback::forget).
    link_fallback::forget();
    // And un-latch the phase mirror (audit 3.3), same reason as bt_driver's exit funnel: on a preempt
    // or go-quiet `bt_driver::run` may never have been entered, so its own idle publish never fires.
    bt_driver::publish_bt_phase(ocbm_proto::BTP_IDLE);
}

/// `panic = "abort"` (workspace-wide) means the default hook's stderr line is the only trace of a
/// crash the supervisor sees — prefix it so it's greppable in the merged host log stream.
fn install_panic_hook(name: &'static str) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("[{name}] PANIC: {info}");
        default_hook(info);
    }));
}

fn main() {
    install_panic_hook("btd");
    let shutdown = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, shutdown.clone())
        .expect("register SIGTERM handler");

    // (#63 child-reaping is handled by double-forking the detached daemons in av::spawn_detached so they
    // reparent to init — NOT by SIGCHLD=SIG_IGN, which would make every Command::status() in this process
    // return ECHILD and break bt_bringup + av::running(). See spawn_detached.)

    log("starting -- wireless CarPlay (Phase A1: Bluetooth discoverable + pairing + SDP)");
    // A btd the supervisor started before Bluetooth is up (`handover`): its first session waits for the controller.
    let mut cold_wait = handover::requested();
    if cold_wait {
        log("started before Bluetooth is up (the boot preload is attaching it): the first session waits for the controller");
    } else {
        log_radio_caps();
    }

    // ARMED (tools/session_supervisor.sh, "Armed Bluetooth"): started between host sessions, this btd brings the
    // controller up invisible and waits for the next host's go (armed.rs). Nothing below runs before the go, so
    // everything this process builds for a session is built when the host is here, as in a btd started at its
    // arrival. A btd started at the host's arrival (today's path, and the fallback) skips this.
    let mut from_armed = None;
    if armed::requested() {
        // Taken now and spent: its "opened" word (radio_hal.sh's bt_on) is never this btd's, whose arm opens the
        // controller itself, so a later session's bring-up does its DOWN/UP.
        let _ = just_opened();
        let name = carplay_iap2_core::message::accessory_name(ACCESSORY_BRAND);
        match armed::run(&shutdown, HCI_DEV, &name) {
            armed::Outcome::Go { armed_name } => from_armed = Some(armed_name),
            armed::Outcome::Exit(0) => return,
            armed::Outcome::Exit(code) => std::process::exit(code),
        }
    }

    // ===== A host session begins here (after go) =====
    // From this line on the process is the host session's: at its start for a btd the supervisor started at the
    // host's arrival, after the go for an armed one. Anything that belongs to "a host session begins" goes here,
    // once per process, before the control port and the claim loop.

    // A fresh process asserts idle (audit 3.3): `/tmp/bt_phase` survives a crash/restart of this
    // daemon, so without this the previous process's deepest phase would be read as ours.
    bt_driver::publish_bt_phase(ocbm_proto::BTP_IDLE);

    // Logged once per streak, not every retry -- wired can plausibly stay active a long time and a
    // line every 3s for hours would just be journal noise.
    let mut denied_logged = false;
    let mut standalone_logged = false;

    // ⚠️ PI-VERIFIED ONLY (2026-08-16). This block and the SessionClaim guard below replaced a
    // per-session Control plus a hand-rolled compare_exchange/store pair. It touches the path that
    // decides whether an INBOUND CONNECT IS ACCEPTED, which is the CCPA's primary path — and it has
    // only been run on the Pi. 64 unit tests pass; a paired phone on a CCPA is a different claim.
    //
    // PROCESS-lifetime, deliberately outside the claim loop below.
    //
    // `run_active_session` is re-entered on every arbiter preempt/re-claim. Building these per
    // entry meant the previous control listener kept the port, the new bind failed EADDRINUSE, and
    // every device-management request thereafter mutated an orphaned Control while still answering
    // {"ok":true}. Binding here also means the device screen works during bring-up and while the
    // WIRED transport holds the arbiter — which is exactly when a driver looks at it.
    let session_active = Arc::new(AtomicBool::new(false));
    let ctrl = Arc::new(control::Control::new(session_active.clone()).keeping_holds_in(control::SWITCH_HOLD_FILE));
    control::serve(ctrl.clone());

    while !shutdown.load(Ordering::Relaxed) {
        match arbiter_client::try_claim(ARBITER_SOCK) {
            Ok(arbiter_client::ClaimResult::Granted(reader)) => {
                denied_logged = false;
                let wait = std::mem::take(&mut cold_wait);
                run_active_session(&shutdown, Some(reader), &ctrl, &session_active, from_armed.take(), wait);
            }
            Ok(arbiter_client::ClaimResult::GrantedStandalone) => {
                if !standalone_logged {
                    log("no arbiter present -- running standalone (single-transport) until it is wired in");
                    standalone_logged = true;
                }
                let wait = std::mem::take(&mut cold_wait);
                run_active_session(&shutdown, None, &ctrl, &session_active, from_armed.take(), wait);
            }
            Ok(arbiter_client::ClaimResult::Denied) => {
                if !denied_logged {
                    log("wired is active -- waiting for it to end before going discoverable");
                    denied_logged = true;
                }
                thread::sleep(Duration::from_secs(3));
            }
            Err(e) => {
                log(&format!("arbiter connect failed: {e} -- retrying"));
                thread::sleep(Duration::from_secs(3));
            }
        }
    }
    log("SIGTERM received -- exiting");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THE DEFAULT PATH, pinned (the 21 Nov review, I): no `OCBM_BTD_WAIT` (`handover::requested`, its own test) means
    /// no wait, and a session that did not wait takes today's bring-up, never the handover's; the bound's end and only
    /// it forces the DOWN/UP; an armed go goes first, as before.
    #[test]
    fn a_session_that_did_not_wait_takes_todays_bring_up() {
        let h = handover::Handover { handed_ms: 6850, hci_up_ms: 6820 };
        assert_eq!(first_bring_up(None, None), FirstBringUp::Today, "the default: no wait");
        assert_eq!(first_bring_up(None, Some(handover::Go::BtOn)), FirstBringUp::Today, "bt_on over: today's");
        assert_eq!(first_bring_up(None, Some(handover::Go::Handover(h))), FirstBringUp::FromHandover(h));
        assert_eq!(first_bring_up(None, Some(handover::Go::Bound)), FirstBringUp::Full, "the bound: the DOWN/UP");
        assert_eq!(first_bring_up(Some("CarLink"), None), FirstBringUp::FromArmed("CarLink"));
        assert_eq!(first_bring_up(Some("CarLink"), Some(handover::Go::Handover(h))), FirstBringUp::FromArmed("CarLink"));
    }
}
