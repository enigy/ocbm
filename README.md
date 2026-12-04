# OCBM — open-source CarPlay firmware userspace for the Carlinkit CPC200-CCPA

CarPlay, wired and wireless, over one open transport (OCBM), with the host app
[Carlink](https://github.com/enigy/carlink) on an Android Automotive head unit.

> **Documentation:** [docs/README.md](docs/README.md) is the map — three categories
> (`carplay/`, `wireless/`, `ops/`), capped at 10 documents each by `tools/docs_check.py`.
> One topic, one file: correct the owning document, never add a dated sibling.

> **License:** [Unlicense](LICENSE) — public domain. The code is original; external projects
> were reference points only, and what was consulted is recorded in [NOTICE.md](NOTICE.md). The
> adapter's `carplayd` links libfdk-aac, its `ocbm-wpa_supplicant` is wpa_supplicant (BSD) with
> libnl (LGPL-2.1), every program on it links musl (MIT), the C library, and its Rust programs link
> crates from crates.io, the Rust standard library and zig's runtime (MIT, Apache-2.0, BSD-3-Clause
> and others): each carries its own licence (see NOTICE.md).

> **Scope & authorization:** licensed Apple/MFi developer, genuine hardware, ordinary accessory development — not security work. See [docs/ops/07_AUTHORIZATION.md](docs/ops/07_AUTHORIZATION.md).

**What it is.** The CPC200-CCPA is a small ARM Linux dongle that plugs into a car's USB port; an
iPhone connects to it and the car gets **CarPlay**. This project replaces the dongle's closed
userspace with open code, and pairs it with a host app that does the decode and rendering. The two
talk **OCBM**: the dongle owns the stable, hardware-bound half, the app owns the half that changes
with every iOS release.

An open, Rust-first replacement for the CCPA's stock projection stack (Carlinkit "riddleBox":
`ARMadb-driver` / `AppleCarPlay` / `ARMiPhoneIAP2`), running as ordinary userspace on the same
hardware. It reuses the adapter's **hardware** — WLAN/BT radios and the onboard genuine Apple
**MFi 2.0C** authentication coprocessor (`/dev/i2c-1 @0x11`), used the way Apple's accessory
program intends — and its **factory vendor boot stack** (HAB-signed U-Boot + OTPMK-encrypted
kernel 3.14.52), which this project never modifies and treats as fixed platform firmware (a BIOS).
Everything above the kernel is rewritten open-source.

> **The problem this solves:** the stock CCPA ships an older, deliberately stripped CarPlay
> implementation — old SDK, H.264 only, features dropped. Replacing the userspace gets current,
> full-featured HEVC CarPlay, and keeps it current: new features land app-side. No phone
> modification, no custom PCB, no soldered MFi chip.

---

## Requirements

- A genuine **Carlinkit CPC200-CCPA** adapter (i.MX6UL, 123 MB RAM, jffs2 rootfs, on-board MFi 2.0C
  coprocessor).
- An **iPhone**, and an active **Apple Developer Program membership** for the licensed CarPlay SDK
  material the protocol work is checked against.
- An Android Automotive head unit running Carlink, which installs and updates the adapter.
- To build: Rust (nightly with `rust-src`), `rustup target add armv7-unknown-linux-musleabihf`, zig
  and `cargo install cargo-zigbuild` (the box binaries cross-compile with the zig linker — no Linux VM
  needed), and the fdk-aac 2.0.3 source at `scratchpad/fdk/src`.

## Getting started

| Step | Where |
|---|---|
| Build the box daemons and the host CLI | `./build.sh` — detail in [`docs/ops/00_BUILD_AND_DEPLOY.md`](docs/ops/00_BUILD_AND_DEPLOY.md) |
| Install OCBM on a stock adapter | Carlink's adapter page (through Carlink's USB bridge), or the installer image (`tools/make_ocbm_installer.sh`) from a USB stick |
| Update an adapter that runs OCBM | Carlink's adapter page, or the update package from a USB stick: [below](#updating-an-adapter-that-runs-ocbm) |
| Move a hand-installed adapter to the one-file install (over-the-air updates) | [`MIGRATING.md`](MIGRATING.md) |
| Recover a wedged or bricked box | [`docs/ops/01_RECOVERY.md`](docs/ops/01_RECOVERY.md) |
| Verify a change before committing | `tools/run_tests.sh`, `python3 tools/docs_check.py`, and the test plans in [`docs/ops/02_TESTING.md`](docs/ops/02_TESTING.md) |

## Updating an adapter that runs OCBM

An update needs free flash while it runs: the files it replaces stay on the adapter until the new version has passed its
trial, so that the adapter can go back to them, and the new files sit beside them (at about 0.7 of their size, with
384 KB kept spare). A finished adapter (stock CarPlay removed) typically has about 4.2 to 4.7 MB free; one still in its
install trial has about 1.2 MB (about 0.6 MB if the 3.0.0 image installed it), and finishes its install first.

From OCBM 3.0.0, the update package updates from OCBM 2.7.1 only. An adapter on 2.7.0 or older updates in
two steps: to 2.7.1 first, with the published v2.7.1 package (it needs about 2.5 to 3.3 MB free, depending on the version
the adapter runs), then to 3.0.0 (about 2 MB). Each step is a trial of its own, and Carlink asks before each.
From a USB stick that is two passes, one package on the stick at a time: v2.7.1's first, then 3.0.0's once
`OCBM_RESULT.txt` says UPDATED. The installer image is still one step, on a stock adapter and on any OCBM version, given
room for the whole update at once. Details and figures: [`MIGRATING.md`](MIGRATING.md), "After the migration: trial,
final and updates"; for maintainers, [`docs/ops/00_BUILD_AND_DEPLOY.md`](docs/ops/00_BUILD_AND_DEPLOY.md), "Update
packages".

## The one hard constraint (the vendor floor)

The i.MX6UL boot ROM enforces HAB signature verification and the kernel is per-chip OTPMK-encrypted,
so **U-Boot + kernel are fixed platform firmware** — untouched here. All CCPA behavior is userspace,
and userspace is 100% open in this project. Practical implication of the fixed kernel: no
configfs/gadgetfs/functionfs, so the adapter uses the kernel's existing USB-gadget functions
(`f_accessory` bulk + `f_ncm`). See [`docs/carplay/00_ARCHITECTURE.md`](docs/carplay/00_ARCHITECTURE.md),
which covers the architecture and the transport.

---

## Status

Open work and the pick-up point: **[docs/ops/04_OPEN_ITEMS.md](docs/ops/04_OPEN_ITEMS.md)**.

**CarPlay — wired and wireless, end to end.** HEVC up to 2400×960, every `audioType` negotiated and
decoded, mic uplink, touch and HID, metadata (NowPlaying, route and lane guidance, call state), the
instrument-cluster stream. Wireless rides BT pair -> WiFi handoff -> AirPlay/RTSP -> OCBM; the
inbound iAP2 carrier is the RemoteControlSession DataStream, stream type 130.

**Installs and updates from the head unit.** Carlink converts a stock adapter with the one-file
install (a reversible trial, then a commit; through Carlink's USB bridge), updates it with an update
package over USB or the Wi-Fi link, and can take it back to stock from its own flash backup.

**CarPlay only, since OCBM 1.0.5.** Android Auto, the Bluetooth headset profiles (HFP/HSP/SCO), the
host MFi relay, the IP/Ethernet bridges and benches, the app-driven SETUP relay, the GM bridge role
and the Raspberry Pi and C2Air ports left the tree in that release. Their protocol numbers are
retired, never reused (`crates/ocbm-proto/src/lib.rs`), and tag
[`v1.0.4`](https://github.com/enigy/ocbm/tree/v1.0.4) keeps all of it.

**One protocol definition.** `crates/ocbm-proto` is canonical. Carlink keeps its own copy of the
constants and checks it against this crate.

## Architecture in brief

Full detail: [`docs/carplay/00_ARCHITECTURE.md`](docs/carplay/00_ARCHITECTURE.md). The governing
doctrine is app-driven configuration ([`docs/carplay/04_CAPABILITIES_AND_CONFIG.md`](docs/carplay/04_CAPABILITIES_AND_CONFIG.md)):
anything configurable is owned by the app, the box presents what the app pushes, and box placement is
earned rather than designed in.

**The split is by stability, not by transport.** The adapter owns the parts Apple keeps
backward-compatible forever — the iAP2 accessory handshake, MFi 2.0C authentication on the on-board
coprocessor, HomeKit pair-setup/pair-verify, and the ChaCha20 session-key derivation. The host app
owns what changes with every SDK: A/V decode, UI and input, and the configuration the AirPlay SETUP
negotiation is answered from (codec, resolution, screens, audio formats, feature enablement).

| | Adapter (rarely changes) | Host app (where features live) |
|---|---|---|
| Owns | iAP2 handshake, MFi auth, pairing, key derivation, SETUP answered from the pushed config, the OCBM mux | decode, render, input, the YAML config |
| Media | forwards encrypted A/V untouched — never decodes or re-encodes it | decrypts with the adapter-provided ephemeral key, decodes HEVC |
| Config | presents what the app pushed | single source of truth |

The adapter does parse CarPlay above pairing — it answers SETUP including the `enabledFeatures` echo,
reads the decrypted `/command` channel, decrypts the type-130 DataStream and relays iAP2 TLVs. What it
never touches is the media itself.

**No OS network interface.** The host app claims the adapter by VID:PID (`0x1314:0x2d00`) and speaks a
bulk protocol entirely inside the app — OCBM, the open replacement for the stock `0x55AA55AA` typed-bulk
protocol. The OS only ever sees "an app claimed a USB device".
[`docs/carplay/01_OCBM_PROTOCOL.md`](docs/carplay/01_OCBM_PROTOCOL.md).

**Two secrets, not one.** The MFi private key never leaves the coprocessor; all MFi crypto happens on
the box and the app sees only status. The ChaCha20 session key is derived at pair-verify, is ephemeral
and per-connection, and is what lets the app decrypt A/V the adapter forwarded untouched.

**HEVC, not H.264** — the stock box negotiated H.264 High every session. Both sides of the assertion
are driven by the app's `enablesHEVC`: the adapter emits `hevcInfo` in `/info` and the `hevc` token in
the SETUP `enabledFeatures` echo. [`docs/carplay/06_AV_PIPELINE.md`](docs/carplay/06_AV_PIPELINE.md).

**Config is an Apple-shape `VehicleConfig` YAML** held app-side and pushed at SUBSCRIBE; the box never
persists it. [`docs/carplay/04_CAPABILITIES_AND_CONFIG.md`](docs/carplay/04_CAPABILITIES_AND_CONFIG.md).

Rejected alternatives and why, so they are not re-litigated:
[`docs/carplay/00_ARCHITECTURE.md`](docs/carplay/00_ARCHITECTURE.md).

## The Wi-Fi link's hotspot mode: one radio, one channel

Carlink can also reach the adapter over Wi-Fi (OCBM over TCP, [`docs/carplay/01_OCBM_PROTOCOL.md`](docs/carplay/01_OCBM_PROTOCOL.md)).
The link's first set-up goes over USB (USB direct, where you allow USB access when Android asks, or Carlink's USB
bridge); from then on Carlink reaches the adapter over Wi-Fi, and falls back to USB only through its USB bridge
([Carlink](https://github.com/enigy/carlink)'s README, "Install for Wi-Fi"). In the hotspot mode the adapter joins the
iPhone's Personal Hotspot as a client (the station keeper, `/script/wifi_sta.sh`) and so does the head unit, on the
band set on the iPhone (Maximize Compatibility on: 2.4 GHz).
The adapter has **one radio**, so its station and the access point the phone's CarPlay uses share one channel: each AP
start takes the hotspot's channel where the station has joined or just heard it. Other devices on the hotspot can reach
the adapter's CarPlay receiver too, so share the hotspot's password only with people you trust (a known limit of 3.0.0,
in its release notes).

OCBM is made for vehicles in the United States: its 2.4 GHz change, made whenever a Wi-Fi link is set up, turns off the
radio's energy detect, which European rules require.

**The hotspot on another channel while CarPlay streams** (it was off when CarPlay started on the AP's own channel, 5 GHz
36 in the factory `hostapd.conf`, and then appears on 2.4 GHz; or it changes band mid-drive): by design no AP is moved
under a phone's session, which would drop CarPlay for a few seconds. The Wi-Fi link stays down for that session, Carlink
stays on USB through its USB bridge (without the bridge Carlink has no USB to go to: it waits for the adapter on Wi-Fi,
with no host attached), and the next AP start, at the next CarPlay session or the adapter's next start, follows the
hotspot. With no phone handed the AP's settings yet, the AP moves by itself once two looks a minute apart
hear the hotspot elsewhere (about 2-3 minutes into a session); a session the adapter started itself, with no host
attached, starts again once on the hotspot's channel. To avoid it, have the hotspot on before the adapter starts. A link
set up while CarPlay runs takes effect from the adapter's next start. Carlink shows the road a session uses on Settings ›
About and under Adapter connection: "Connected over Wi-Fi (hotspot)", "Connected over USB (bridge)" or "Connected over
USB (direct)".

**The AP's name follows its channel.** When the AP follows the hotspot onto a channel other than its own, its name ends
with that channel: `CarLink-xxxx-Ch6` on channel 6, `CarLink-xxxx-Ch149` on channel 149, with the same password. An
iPhone that is on no Wi-Fi network when CarPlay starts goes to the channel where it last used a network of that name,
not always the one the adapter tells it, and then times out; one name per channel leaves it nothing else to remember.
Wi-Fi lists near the car show that name while the AP runs. With no link, on its own channel, and in the Adapter's Wi-Fi
mode, the AP keeps its plain name, `CarLink-xxxx`.

**If the phone does not join.** Once the adapter has told the phone the AP's settings on the hotspot's channel, it
waits 35 seconds (the phone itself waits 30) for a device to join that AP. If none does, it gives the hotspot link up:
it stops its station, brings the AP back as with no link (its own channel and name) and calls the phone again at once,
so CarPlay comes up as it would with no link set up, with Carlink on USB through its USB bridge. The link stays stored,
and Reset connection, Close app or the display going off in Carlink (each ends Carlink's session with the adapter), a
new link set-up, or the adapter's next start tries it again. Without the bridge Carlink has no USB to go to and no
session with the adapter to end: it keeps looking for the adapter on Wi-Fi. So when no Carlink has attached on any road
within 60 seconds of the link being given up, the adapter takes it back by itself: its station joins the hotspot again,
Carlink finds the adapter there, and the next CarPlay start follows the hotspot again. After that the adapter gives the
link up no more until its next start or a new link set-up: a phone that misses the AP on the hotspot's channel again is
called again about every 90 seconds, as before this fallback, and Carlink keeps its road to the adapter. USB direct,
chosen in Carlink with USB access allowed when Android asks, also reaches the adapter meanwhile (read from Carlink's
code). Neither the fallback nor its 60-second lapse has run on hardware yet.

Detail: [`docs/wireless/01_BT_AND_RADIO.md`](docs/wireless/01_BT_AND_RADIO.md), "The Wi-Fi link's station beside the
AP: the hotspot mode", with "The AP's name follows its channel" and "The hotspot mode's fallback".

---

## Reproducibility bar

The one-file install needs only the head unit and a USB stick: the stock firmware runs an update
image from the stick, and that image installs OCBM after writing the adapter's flash backup to the
stick. An **SPI flash programmer** is the brick-proof offline recovery path. No phone modification,
no soldered chip. See [`docs/ops/01_RECOVERY.md`](docs/ops/01_RECOVERY.md).

---

## Layout

| Path | Contents |
|---|---|
| `docs/carplay/`, `docs/wireless/`, `docs/ops/` | The whole corpus, capped at 10 documents per category by `tools/docs_check.py`. Start at [`docs/README.md`](docs/README.md) |
| `crates/ocbm-proto/` | OCBM wire codec (envelope, channels, Reassembler, CRC-32) and the table of retired numbers — shared by box + host |
| `crates/box-common/` | The box-side foundation the daemons share: OCBM re-export, the session/projection-owner flags, the adapter's network constants |
| `crates/bt-common/` | btd's Bluetooth primitives: raw HCI scan enable, kernel RFCOMM, a `bluetoothd`-less SDP server, the pairing agent |
| `crates/vendor/` | Nine crates vendored in on 2026-07-13 to make the tree self-contained: `receiver`, `pairing`, `rtsp`, `mfi`, `eld-codec` from the archived `ncm_carplayd` tree; `iap2-core`, `metadata`, `wireless` from the `carplayd` tree; `mfi-i2c-local` written here. All but `wireless` are path-dependencies only (`Cargo.toml` `exclude`); `wireless` is the workspace member producing `btd` (the BT/WiFi wireless-CarPlay stack) |
| `ccpa/ocbmd/` | Box OCBM daemon (armv7-musl), over `/dev/usb_accessory`: CTRL `0x00` (incl. SUBSCRIBE/heartbeat/presence → `/tmp/host_present`) / CONSOLE `0x02` (root PTY) / FILE `0x11` / VIDEO `0x20` / MEDIA_AUDIO `0x21` / ALT_AUDIO `0x22` (voice sink, seam `:9003`) / METADATA `0x23` (seam `:9004`) / ALT_VIDEO `0x24` (cluster screen, seam `:9005`) / INPUT `0x30` (HID uplink) / MIC `0x31` (mic uplink) / MGMT `0x40` (Carlink's adapter page) / LOG `0x42` (the box log). Authoritative list: `crates/ocbm-proto/src/lib.rs` |
| `ccpa/iap2d/` | Box iAP2 accessory daemon (armv7-musl): handshake + local-i2c MFi → Identify |
| `ccpa/carplayd/` | Box AirPlay daemon (armv7-musl): receiver_core `ControlServer` + `LocalMfiSigner` (local i2c) → pair-setup/verify on `:5000` → derives the session key → forwards **encrypted** A/V and hands the per-stream key; mDNS discovery in-process; disk-backed PeerStore (`/etc/carplay_peers.bin`) |
| `ccpa/installer/` | The one-file install and its update path: `once.sh` (Stage A, from the stick), the start-time dispatcher, self-test, finish, update, go-back and restore scripts, `prune.list`, `retired.list` |
| `ccpa/rootfs/` | The boot path (`ocbm_boot.sh`) and the chipset-neutral radio seam (`radio_detect.sh`, `radio_hal.sh`, `radio_ap_up.sh`) |
| `host/ocbm-host/` | Host OCBM client (rusb/libusb) for the bench: hello/console/settime/ncm/install/push/pull/av/session/**avdec** (SUBSCRIBE + heartbeat + decrypt A/V) |
| `accessory_init/` | `iap_role_switch.c`/`.armv7` — issues Apple's standard `0x51` host-role USB control request over raw usbfs (no libusb, so it runs on the stripped appliance). **First-party, implemented from documentation**; the only C binary the box ships (built by `build.sh`, installed to `/usr/bin`) |
| `tools/` | Build and ops: the installer and update-package builders and their tests, `session_supervisor.sh` + `projection_up.sh` (lifecycle actor + IDLE→projection bring-up), the stock-restore tools, `uart_push.sh` (file deploy over the serial console), `boxsh.py`, `docs_check.py`, `run_tests.sh` |

---

## Reference material (locations + what each is authoritative for)

**Apple CarPlay Kit SDK — the single source of truth for the CarPlay/iAP2 protocol AND the config schema.**
`/Applications/Xcode.app/Contents/SharedFrameworks/DeviceKit.framework/Versions/A/PlugIns/CarPlaySimulator.devicekitplugin`
(Xcode 27 beta; bundled `Contents/Frameworks/CarPlaySDK.framework`). Accessed under an active Apple
Developer Program membership — licensed first-party material used under the developer program, obtained directly from the SDK install. Use it for:
- protocol truth (link/state/message framing, TLV layouts, message ids);
- the **YAML config schema** — `Contents/Resources/VehicleConfigs/Configs/*.yaml` (Standard, Widescreen,
  Portrait, Instrument Cluster, Navigation, Minimum…) and the feature toggles in the `MacOS/CarPlaySimulator`
  binary (`_enablesHEVC`, `_enablesMainBufferedAudio`, `supportsAltScreen`, cluster config…).

**`CPC200-CCPA_resources` — community interoperability documentation for the original firmware + protocol.**
Authoritative for how the stock box worked:
`documentation/02_Protocol_Reference/{usb_protocol,video_protocol,audio_protocol,carplay_handshake,
inbound_session_sequence,command_ids}.md`, `documentation/04_Implementation/host_app_guide.md`,
`documentation/01_Firmware_Architecture/hardware_platform.md`. Documents the `0x55AA55AA` framing, the
full message catalog, video (H.264 + 20-byte sub-header) / audio (PCM + 12-byte sub-header), and the
**host config flow** (`Open` 0x01, `BoxSettings` 0x19, `SendFile` 0x99 → AirPlay SETUP `viewAreas`) —
the field set our YAML absorbs. NOTE: the stock box *terminated + stripped*; we mirror its transport
model, not its scope.

**`ncm_carplayd` — the Rust CarPlay receiver these crates came from.** `receiver_core/` =
independent, from-documentation Rust receiver (RTSP, SRP/25519 pairing, MFi-SAP, ChaCha20 decrypt,
typed A/V seams) — the code cross-compiled to the box.

**`carplayd` — Apple-spec iAP2 core + reinforcing session reference.** `crates/iap2-core/` = the
transport-agnostic iAP2 link/state/message/spec crate `iap2d` depends on (`src/spec.rs`
machine-generated from the Apple plugin; `src/link.rs` holds the coalesced-read fix from this project).

**Chip backups stay out of the repo.** The one-file install writes each adapter's flash backup to its
own USB stick (`OCBM_BACKUP/<id>`), and that backup is what takes it back to stock. It holds the
adapter's Wi-Fi password and Bluetooth keys: keep it private and out of every repository.
