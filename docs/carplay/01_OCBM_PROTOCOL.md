# 02 — OCBM: the Open CCPA Bulk Multiplexer

> **STATUS:** CURRENT · the OCBM wire specification, kept in step with `crates/ocbm-proto` and
> `ccpa/ocbmd`

OCBM is the open replacement for riddleBox's `0x55AA55AA` protocol. Like it, OCBM is a **framed
multiplexer** over the single `/dev/usb_accessory` bulk pipe (one IN stream + one OUT stream): a
stable envelope carries many logical channels, discriminated by a channel id.

The design contract: **the envelope never learns about features.** New codecs, audio formats,
screens, and future phone-OS features are carried as *self-describing data inside channels*, never as
new envelope fields or a new wire version.

**Retired numbers.** OCBM 1.0.5 (8 Nov 2026) made the adapter CarPlay-only, and the channels,
control messages, capability bits and markers that served Android Auto, the host MFi relay, the IP
and Ethernet bridges, the throughput benches, the app-driven SETUP relay and Bluetooth call audio
left the protocol. Their numbers are **reserved, never reused**: an older Carlink or box build would
read them the old way. `crates/ocbm-proto/src/lib.rs` lists them in a comment table, not as
constants, and §"Retired numbers" below repeats it. Their specification is at tag
[`v1.0.4`](https://github.com/enigy/ocbm/blob/v1.0.4/docs/carplay/01_OCBM_PROTOCOL.md).


## The protocol has one definition, and it is checked

`crates/ocbm-proto/src/lib.rs` is the protocol. The host app restates its constants by hand:

| Implementation | File |
|---|---|
| box daemons (Rust) | `crates/ocbm-proto/src/lib.rs` — **canonical** |
| Carlink (Kotlin) | `app/src/main/kotlin/com/carlink/ocbm/OcbmProto.kt` in [enigy/carlink](https://github.com/enigy/carlink) |

Carlink keeps a copy of `lib.rs` (`proto/ocbm-proto.lib.rs`) and its `tools/proto_check.py` checks
`OcbmProto.kt` against it. Refresh that copy whenever this file changes. A value that disagrees is an
error: two ends of one link mean different things by the same byte. A constant the client has not
defined yet is reported as a gap, and is an error only for the core set — channel ids, `CT_*`
opcodes, frame flags — which every client must be able to name even where it does not act on the
opcode.

## Envelope (v1)

16-byte header, little-endian, on both bulk directions:

```
off 0:  magic    u32   = 0x4F43424D  ("OCBM")   ; resync marker
off 4:  length   u32                             ; payload byte count
off 8:  channel  u16                             ; logical channel (the "type")
off 10: flags    u8                              ; bit0 SOM, bit1 EOM (fragment), bit2 REPLAY, bit3 NEW_SOURCE
off 11: hcheck   u8                              ; XOR of header bytes 0..=10 (resync robustness)
off 12: seq      u32                             ; per-endpoint sequence (debug/telemetry — see below)
off 16: payload  [length]
```

Properties: **resyncable** (scan for `magic`, verify `hcheck`), **fragmentable** (SOM/EOM for
messages larger than a comfortable transfer), and **skippable** (`length` lets any receiver skip
unknown content). Bulk is a byte stream, so all message boundaries are OCBM's, not USB's.

**`F_REPLAY` (bit2, added 2026-08-27):** set by the box on a box→host state-mirror frame emitted
because the box had no prior value for that state — a fresh `CT_SUBSCRIBE`, or the first read after
an `ocbmd` restart — rather than because the state changed. It answers the one question a re-emitted
mirror cannot otherwise answer: *is this news, or is this what I already knew?* A mirror sourced from
a flag file that is never cleared otherwise replays as a live event on every reattach. Purely
advisory, and **no receiver on either end validates flag bits**, so the two sides may adopt it
independently and in either order. Reasoning: [../ops/06_CORRECTIONS_LEDGER.md](../ops/06_CORRECTIONS_LEDGER.md) `R-02-4`.

**`F_NEW_SOURCE` (bit3, added 2026-09-03):** set by the box on the FIRST frame it forwards from a
newly accepted A/V seam connection (`:9001`–`:9005`). A re-SETUP reconnects the seam and ocbmd
replaces the previous producer *without draining it*, so the host's byte-stream reassembly for that
channel may still hold a partial message from the old producer; this bit says "drop that remainder,
my bytes start at a message boundary". It is connection-lifecycle knowledge ocbmd already has — the
seam payload itself is forwarded untouched, so it does not breach *the box forwards, the app
processes*. Advisory exactly like `F_REPLAY`. See the audio-lane correction below for what it fixes.

**`seq` as implemented:** each endpoint keeps **one global counter across all channels** —
monotonically increasing (wrapping), stamped on every frame it sends, reset to 0 by ocbmd on a new
HELLO. It is **debug/telemetry only; no receiver validates it** (`Reassembler::next` doesn't even
surface it). A per-channel *validated* sequence is a possible future hardening: it would make the
splice after an OOM-backstop queue clear (out_hi / out_lo cap hit) detectable at the receiver
instead of silent.

> New magic vs. reusing `0x55AA55AA`: a new magic keeps OCBM cleanly distinct from stock so the
> two can never be confused. Reusing the stock envelope would reduce changes to a `carlink_native`
> that already parses it — a transition-compat option, not the default.

## Handshake (CTRL channel, first thing after the host claims the interface)

```
host → box:  HELLO   { ocbm_version, host_instance_nonce }
box  → host: HELLO_ACK { ocbm_version, box_caps, active_mode }
host → box:  MODE_SELECT { mode }        (only when the host wants a non-default mode)
```

- **A host sends nothing but `HELLO` until it has a `HELLO_ACK`** (sending `HELLO` again is fine). A
  one-file install's trial takes a host's first other frame as the proof that `ocbmd` answered it
  (`/tmp/ocbmd_answered`, [../ops/01_RECOVERY.md](../ops/01_RECOVERY.md)), so a host that carried on
  without the ACK would vouch for a box that never answered. Carlink and `ocbm-probe`
  hold to this; `ocbm-host` pushed its clock and ran its verb after "no HELLO_ACK" until 2 Nov, and
  now exits 1 instead.
- `HELLO_ACK`'s `box_caps` mirrors CarPlay's own negotiation (see Extensibility) so the two ends
  evolve independently; unknown capabilities are ignored. There is **no host→box capability word** —
  that slot is the host instance nonce (see the note under the CTRL table). A host's capability is
  expressed by which channels and opcodes it actually uses.
- **Optional host label** (added 2026-08-27). Anything after the nonce in `CT_HELLO` is an optional
  UTF-8 label naming *what kind* of host this is (Carlink, bench tooling), which was previously
  unanswerable. The
  box filters control characters, caps it at 64 chars, logs it, and reports it in `MGMT_INFO` as
  `host_name`. Purely diagnostic — nothing gates on it, and an absent label reads exactly as before.
  Additive in both directions: the box already ignored bytes past the nonce, and an older box still
  does.
- `mode` is host-selected. **Branch as early as possible** — before any projection machinery —
  so a rescue mode shares almost no fate with the CarPlay stack. As implemented, the box answers
  `HELLO` immediately, so `HELLO_ACK`'s `active_mode` reports the mode in force *at HELLO time* —
  `PROJECTION` on a fresh link, `CONSOLE` only if an earlier `MODE_SELECT` on this same ocbmd already
  switched it (the PTY outlives a host detach; it is dropped only when the console shell exits).
  It is **not** an acknowledgement of your own `MODE_SELECT`, which is a separate handler arm that
  never answers on CH_CTRL — its only reply is the `[ocbmd] CONSOLE attached (root)` banner on
  `CH_CONSOLE`.

### CTRL message types (first payload byte on CH_CTRL = `0x0000`)

> **CORRECTED 2026-08-27:** `0x19` `CT_PROJ_MODE` had no row anywhere in this document and a stray
> blank line split the table in two below `0x18`; the opcode range quoted under "Self-describing
> streams" still read `0x01`-`0x18`. Both fixed in place — [../ops/06_CORRECTIONS_LEDGER.md](../ops/06_CORRECTIONS_LEDGER.md) `R-02-3`.

| Byte | Message | Direction | Payload after the type byte |
|---|---|---|---|
| `0x01` | `HELLO` | host→box | `[ver u8][instance u32 LE]` — the trailing u32 is the host **instance nonce**, not caps. See the note below the table |
| `0x02` | `HELLO_ACK` | box→host | `[ver u8][caps u32 LE][active_mode u8]` |
| `0x03` | `MODE_SELECT` | host→box | `[mode u8]` |
| `0x05` | `SETTIME` | host→box | `[unix_seconds u64 LE]`; box `settimeofday()`s, then acks `[0x05][unix_seconds u64 LE][status u8]` (`0`=applied, `1`=failed) | (2026-09-03: the macOS client now sends it right after every SUBSCRIBE — until then only the Android client did, and a box that booted unsynced logged every line, read-time and write-time stamped alike, as 2020-01-02)
| `0x14` | `CT_UPLINK` | box→host | `[state u8][rate u32 LE][ch u8][codec u8]` — mic-uplink gate: `1`=on (iPhone opened a type-100 `input=true` SETUP; app starts capturing at rate/ch), `0`=off (TEARDOWN; app stops). `codec` is always `0` PCM S16LE (`4`, mSBC for Bluetooth call audio, is retired). ON is 8 bytes; **OFF stays the 7-byte all-zero form**, so read `codec` only when `len ≥ 8` and default it to 0 |
| `0x15` | `CT_PAIRING_CODE` | box→host | `[6 ascii digits \| empty]` — the wireless SSP Numeric-Comparison code to display for the user to match against the iPhone; empty payload = clear/hide | (macOS app, 2026-09-03: rendered one digit per shaded cell in the main-window overlay, grouped n/2 + n/2 with a dash for even lengths ≥ 4, semantic system colours, VoiceOver label; hidden when the payload is empty. The one-line status only carries the instruction.)
| `0x1C` | `CT_PAIR_CONFIRM` | host→box | `[accept u8]` — the USER'S answer to the `CT_PAIRING_CODE` prompt: `1` = the codes match, pair; `0` = cancel. Any non-zero byte is a yes; a truncated frame reads as **cancel** (an unparseable request must never complete a bond nobody confirmed). SSP Numeric Comparison requires a real yes/no on BOTH devices, so the box no longer auto-accepts: it publishes the code, waits up to **55 s** (inside `pairing_aware_connect`'s 60 s hold), then replies `USER_CONFIRM_REPLY` or `USER_CONFIRM_NEG_REPLY`. ocbmd relays this to btd's control port as `{"cmd":"pair_answer","accept":…}` (127.0.0.1:9115). An answer with no prompt outstanding is ignored. (macOS app, 2026-09-03: **Pair** default/Return and **Cancel**/Escape under the code panel, disabled after one answer until the box clears the code.) See docs/wireless/01_BT_AND_RADIO.md |
| `0x16` | `CT_RADIO` | host→box | `[0 \| 1]` — `0` = radios off now, `1` = clear the inhibit (the pushed cfg still governs). Any other value is logged and ignored; a fresh `CT_SUBSCRIBE` clears the inhibit **unconditionally**, so a config push always overrides a prior `off`. See the note below before trying to change that |
| `0x17` | `CT_BT_PHASE` | box→host | `[BTP_* u8]` — Bluetooth/iAP2 handshake progress. See below |
| `0x18` | `CT_PHONE_IDENT` | box→host | `[utf8 JSON \| empty]` — who the connected phone is: `{"name","deviceID","model","osName","osVersion"}`, lifted from the phone's own AirPlay phase-1 SETUP plist. `deviceID` is the BR/EDR MAC, so it joins `MGMT_INFO`'s bonded list. Sent only while subscribed, on **change** only, re-emitted after each `CT_SUBSCRIBE`; empty payload = no phone's session is live (since 2026-11-02 `carplayd` clears the file when the session ends, so a host connecting between sessions is told no phone, not the last one) |
| `0x19` | `CT_PROJ_MODE` | box→host | `[PM_* u8]` — WHICH projection transport owns the box right now: `0x00` `PM_NONE` (idle), `0x01` `PM_WIRED_CP`, `0x02` `PM_WIRELESS_CP` (`0x03` and `0x04`, the Android Auto owners, are retired). Mirrors the box's single-owner arbitration flag `/tmp/projection_owner`. Sent only while subscribed, on **change** only, re-emitted after each `CT_SUBSCRIBE`. Advisory: an unknown value means "some transport owns the box" — never gate on ordering |
| `0x1A` | `CT_BOX_HEALTH` | box→host | `[BH_* bitmask u8]` — the box's own readiness. Sent only while subscribed, on **change** only, re-emitted after each `CT_SUBSCRIBE`. See below |
| `0x1B` | `CT_LOG_CTL` | host→box | `[enabled u8][cap_kb u16 LE]` — arm/disarm the box→host `CH_LOG` stream. `cap_kb` 0 = the built-in default (256). **Default is OFF**, and it resets to off on `CT_STOP` / host-gone like every other per-session state. Enabling streams from **offset 0** of every source — that IS the backfill, there is no separate dump opcode — then follows EOF. Every line that existed on disk at the moment a source is (re)opened for that offset-0 pass carries `LOG_F_BACKFILL` (see §CH_LOG), so a host can tell "already happened" replay from what happens next. A payload shorter than 2 bytes reads as *disable*: an unparseable request must never leave a stream running the host does not know about. See §CH_LOG |

### `CT_BOX_HEALTH` (`0x1A`) — the box's own readiness (added 2026-08-27)

| Bit | Name | Meaning |
|---|---|---|
| `0x01` | `BH_HCI_PRESENT` | `hci0` exists **and is UP** (`HCI_UP` in `/sys/class/bluetooth/hci0/flags`) |
| `0x02` | `BH_SSP` | Secure Simple Pairing enabled on `hci0` |
| `0x04` | `BH_IAP2D` | `iap2d` running (wired CarPlay identify path) |
| `0x08` | `BH_AIRPLAYD` | `carplayd` running |
| `0x10` | `BH_CARPLAY_WIRELESS` | `btd` running |
| `0x20` | `BH_WLAN_AP` | `hostapd` running — the box is raising its **own** AP |
| `0x40` | `BH_ROOTFS_OK` | rootfs has headroom (≥5% or 2 MB) |

**Why it exists.** Until this, the only way a host could learn anything about the box's health was to
ask — `MGMT_GET_INFO`, a JSON snapshot returned on request and nothing else. Hosts asked once at
bring-up and never again, so a box whose `hci` went away or whose `btd` died mid-session
was indistinguishable from a healthy one. A host cannot evaluate "am I ready **and** is the box ready"
against a snapshot it took minutes ago.

**A bitmask, not JSON, on purpose.** This is on a change-triggered path that can fire during live A/V;
it has to be cheap enough never to think twice about. `MGMT_INFO` remains the place for detail
(identity, bonded list, free space).

**`BH_HCI_PRESENT` — read this bit first when Bluetooth "does nothing".** It now reads `HCI_UP` from
`/sys/class/bluetooth/hci0/flags`, so it reflects the radio's actual power state.

> CORRECTED 2026-08-29, TWICE — the second correction is the one that stands.
>
> It originally tested only that the sysfs NODE existed, which survives `hciconfig hci0 down` —
> exactly how `wireless_down` takes Bluetooth down, since the module is deliberately left attached.
> So the bit did not clear on a mid-session hci-down, the very case it would be most useful for.
>
> The first fix read `HCI_UP` from `/sys/class/bluetooth/hci0/flags` and this section said so.
> **That file does not exist on this box.** The 3.14 kernel's `hci0/` exposes exactly `address
> device name power subsystem type uevent`; the read failed every time and reported "no controller"
> against an `hci0` that was `UP RUNNING` — strictly worse than the node-exists test it replaced,
> and wrong in the most misleading direction, since a clear bit is what this section tells you to
> trust. Caught only by putting it on hardware.
>
> It now uses **`HCIGETDEVINFO`** on a raw HCI socket — the same ioctl `hciconfig` itself uses. One
> `socket` + `ioctl` + `close` per 2 s health tick, no fork and no blocking, which is what ocbmd's
> single-threaded dispatch loop can afford (it also carries the MFi relay and the heartbeat; forking
> `hciconfig` there is what the SSP note already rules out). Verified on hardware both directions:
> `hci0 UP RUNNING` -> bit set; `hciconfig hci0 down` with the node still present -> bit clear.

A **clear** bit still covers the case that matters most, and it is the one that actually bit us: no
controller registered at all. `hci_uart` is a loadable module on the CCPA, and if nothing `insmod`s it
the `n_hci` line discipline is never registered, `hciattach` fails `EINVAL`, and `hci0` is never
created — while the OCBM claim, the MFi relay, `CT_SUBSCRIBE` and `HOST_PRESENT` all still report
success. A health of `0x50` (`btd|rootfs-ok`) with bit 0 clear is that exact signature.
See `../ops/06_CORRECTIONS_LEDGER.md` R-20W-5.

**Cost discipline.** The tick returns immediately when `!subscribed`, so an idle box does no work. SSP
is sampled **once per session**, not per tick: `ssp_enabled_cached()` spawns `hciconfig` behind a 30 s
TTL, and calling it from a 2 s tick would guarantee a fork every 30 s for the life of every session, on
the single-threaded dispatch loop, with a 2 s stall if `hciconfig` ever wedged.

### `CT_RADIO` and `CT_SUBSCRIBE`: the inhibit clear is unconditional

A fresh `CT_SUBSCRIBE` always clears the radio inhibit. Holding it across a same-host/same-cfg
resubscribe was implemented and reverted on 2026-08-27 — it was inert where it was wanted and stranded
the box where it fired. **A host that wants radios down after a reattach re-asserts `CT_RADIO 0`
itself**; an inhibit a host sets is an inhibit that host must release. Reasoning:
[../ops/06_CORRECTIONS_LEDGER.md](../ops/06_CORRECTIONS_LEDGER.md) `R-02-1`.

The session-control opcodes `0x10` `CT_SUBSCRIBE`, `0x11` `CT_STOP`, `0x12` `CT_HEARTBEAT` and
`0x13` `CT_SESSION_EVENT` are deliberately not repeated here — they are specified in the session
lifecycle section below.

> **`HELLO`'s trailing u32 is the host INSTANCE NONCE, not capabilities.** The box has never read
> capabilities from `HELLO` — not in the current handler (the `CT_HELLO` arm of `Daemon::handle` in
> `ccpa/ocbmd/src/main.rs`) nor in the
> oldest one in history. It reads those four bytes as an opaque identifier for the host *process*:
> non-zero, fixed for the lifetime of one host session object, re-sent on every reattach that
> session makes. `0` = not supplied, which the box treats exactly as it did before the field had a
> meaning (the `pl.len() >= 6` and `inst != 0` guards in the `CT_HELLO` arm of `Daemon::handle`
> — a zero or short nonce falls past both and leaves `host_instance` untouched);
> a `HELLO` shorter than 6 bytes is tolerated the same way.
> A **different** nonce arriving while the box still holds a previously-recorded nonce **and** still
> believes a host is present means the previous host died without `CT_STOP`: the box sets
> `host_replaced`, and the next `CT_SUBSCRIBE` turns it into a silent 2 s dip of `/tmp/host_present`
> (`Daemon::rearm_presence_silently`, which dips the flag and holds it for
> `REARM_HOLD` = 2 s) so the supervisor respawns carplayd. The host is told
> `SEV_HOST_PRESENT` only, never `SEV_HOST_GONE` — sending GONE there was measured to tear
> projection down. The **same** nonce is that host reattaching, which sets nothing: `CT_SUBSCRIBE`
> then takes the ordinary path (a fresh `SEV_HOST_PRESENT`, or the plain `set_present(true)` edge if
> presence had already dropped). A predecessor that sent `CT_STOP` is never a replacement — it went
> fully idle, so `present`/`subscribed` are both false when its successor's `HELLO` arrives.
> Only `HELLO_ACK`'s u32 is a capability bitmask.
>
> **Conformance (2026-08-16, updated 2026-09-01).** The Android host supplies a real nonce
> (`CarlinkManager.kt:360`, random per manager, never 0, held stable across the clients it builds).
> `ocbm-host` now does too: `host_instance_nonce()` in `host/ocbm-host/src/main.rs` derives a
> per-process value (pid ⊕ wall-clock nanos, forced non-zero) once and re-sends it, so the bench
> tool exercises replacement detection instead of defeating it. Until 2026-09-01 it sent the
> caps-era constant `0x13`, which was worse than 0 — two successive runs looked like one host to the
> box, so the re-arm never fired.


### `CT_BT_PHASE` (`0x17`) — Bluetooth/iAP2 handshake progress

**Why it exists.** The host is not in the Bluetooth loop at all: the box owns the radio, runs the
whole iAP2 handshake, and answers the `0x5702`/`0x5703` Wi-Fi handoff on its own. `SEV_PHONE_*` do
**not** help — they report an iPhone on the *box's own USB bus*, which in a wireless-only deployment
never happens. So between `CT_SUBSCRIBE` and the phone appearing on Wi-Fi — the longest phase of the
whole session — a host application had **no signal whatsoever**, and could only poll `/tmp/wl.log`
over a debug serial console. A host that wants to prepare for projection (advertise its Wi-Fi
endpoint, stand its A/V consumers up, show progress UI) had nothing to trigger on but a timer.

| Value | Name | Meaning |
|---|---|---|
| `0x00` | `BTP_IDLE` | no BT session in progress |
| `0x01` | `BTP_LINK_UP` | RFCOMM/iAP2 link established (SYN-ACK) |
| `0x02` | `BTP_AUTHENTICATING` | MFi cert/challenge exchange under way (`0xAA01`/`0xAA03`) |
| `0x03` | `BTP_AUTHENTICATED` | `0xAA05` AuthenticationSucceeded |
| `0x04` | `BTP_IDENTIFYING` | `0x1D01` IdentificationInformation sent |
| `0x05` | `BTP_IDENTIFIED` | `0x1D02` accepted — the phone has the accessory |
| `0x06` | `BTP_WIFI_HANDOFF` | `0x5703` sent: the phone now has the hotspot credentials |
| `0x07` | `BTP_PAIR_REJECTED` | the phone rejected 3 re-pair confirmations without a new link key (`ssp_agent`) |
| `0x08` | `BTP_BOND_LOST` | a bonded phone most likely forgot the pairing: it refused the stored link key (`AUTH_FAILED` 0x05/0x06, `ssp_agent`), or answered and then reset the link, or opened no SDP channel (a cut, counted once a round), on 3 or more reconnect pages in a row (`reconnect`; a still-paired phone can hang up once after a power cut, and a reset or cut straight after another phone's page timed out is not counted). The app may ask the driver to forget the adapter on the iPhone and pair again (5 Nov bench) |

**Transport.** `wireless::bt_driver::publish_bt_phase` writes the value to `/tmp/bt_phase`; `ocbmd`'s
`bt_phase_tick` mirrors it to the host on change. This is deliberately the **same mechanism as
`CT_PAIRING_CODE`** rather than a new IPC path: the BT driver holds no handle on the OCBM link (it is
a different process), the flag is last-write-wins so a missed update is self-correcting, and a write
failure can never perturb the handshake it is reporting on.

**Contract for hosts.**
- **Advisory. Never gate on ordering.** Treat an unrecognised value as "progress" and ignore it. A
  reconnect, a retry, or a future firmware may skip or repeat phases; a host that requires a strict
  sequence will hang on hardware that is working correctly.
- **Emitted on change only**, throttled to 500 ms once latched, and **re-emitted on host re-attach**
  so an app that subscribes mid-handshake is not left blind until the next transition (which may
  never come — `BTP_IDENTIFIED` can be the last one for minutes).
- `BTP_WIFI_HANDOFF` is the actionable one for a Wi-Fi receiver: it means the phone has the
  credentials and is about to leave Bluetooth, so the endpoint should already be advertised and the
  A/V consumers already listening.
- Absent or unparseable `/tmp/bt_phase` reads as `BTP_IDLE`; a torn read is never forwarded.

**Compatibility.** Purely additive. An older host ignores an unknown `CT_*` opcode (the CH_CTRL
handler's `else` arm logs and drops it), and an older box simply never sends it — a host must
therefore treat "no `CT_BT_PHASE` ever arrives" as normal and keep whatever fallback it had.


### The `:9003` voice seam tag (legacy / on-box-decrypt mode)

Specified here because the on-box-decrypt mode (`OCBM_FWD_ENC=0`, a dev fallback) still emits it, and
it was previously described only in a source comment. **This is not the seam-v2 framing** — that is the
`[u32 BE len][SEAM_MAGIC][marker]` envelope with `SEAM_KEY`/`SEAM_FORMAT`/`SEAM_PKT` documented **below**
(§"Media transport — committed model"), used when
forward-encrypt is on. The two are wire-incompatible and there is **no discriminator on the wire**:
mode is chosen out-of-band by `OCBM_FWD_ENC` and a consumer must know which it is receiving.

`:9002` (media) carries bare ADTS for AAC-LC, or raw samples for PCM — no framing at all.
`:9003` (everything else) tags every access unit:

```
[rate u32 BE][ch u16 BE][atype u8][len u32 BE][AU]      // 11-byte header
```

`atype` is the CarPlay audio **purpose**, from the SETUP dict's `audioType`:

| `atype` | `audioType` | Notes |
|---|---|---|
| 0 | `media` | routed to `:9002`, so it should never appear on `:9003` |
| 1 | `telephony` | phone-call audio |
| 2 | `speechRecognition` | |
| 3 | `alert` | |
| 4 | `default` / absent | Siri downlink (type 100) or alt-audio (type 101) — distinguish by format |
| 5 | `compatibility` | a **PCM media fallback**, not a voice stream |

**Why the byte exists.** `:9003` multiplexes every non-media stream onto one socket, and the legacy
tag carries no `scid`. Telephony, speechRecognition and the Siri `default` downlink are all
negotiated as AAC-ELD 16 kHz mono, so without `atype` they are byte-for-byte indistinguishable —
`(rate, channels)` yields one bit where five purposes are needed. A consumer forced to guess routes
call audio to the assistant output, which on an Android Automotive head unit means the wrong volume
group and a call whose volume the user cannot adjust.

**`compatibility` is deliberately its own value.** It used to fall into the `default` arm, but it is a
media-carrying PCM fallback: at 48 kHz stereo it is indistinguishable from alt-audio/navigation, so a
consumer routing `atype 4` by format would send it to the nav output and feed PCM to an ELD decoder.

> **Header length changed 10 → 11 bytes** when `atype` was added. A consumer still expecting 10 reads
> `len` from the wrong offset and gets a value in the 16.7–83.9 M range (because `atype` is 1–5 on this
> seam), so the failure is loud — a length-guard trip or a hang, not silent corruption. That is a
> property of the value range, not a designed-in guard: there is no magic or version byte on this seam.

**Session-control opcodes (host-presence, see [`../carplay/02_SESSION_LIFECYCLE.md`](../carplay/02_SESSION_LIFECYCLE.md)).**
On top of the above, CH_CTRL carries the session-control opcodes that gate the whole projection
lifecycle: `CT_SUBSCRIBE` (`0x10`, host→box, + ephemeral YAML config), `CT_STOP` (`0x11`),
`CT_HEARTBEAT` (`0x12`), and `CT_SESSION_EVENT` (`0x13`, box→host, `SEV_HOST_PRESENT` `0x01` |
`SEV_HOST_GONE` `0x02`). `CT_SESSION_EVENT` also mirrors *phone* presence on the box's phone-facing
bus — `SEV_PHONE_PRESENT` `0x03` | `SEV_PHONE_ABSENT` `0x04` — so the app can show a truthful
"waiting for phone" immediately. **`CT_STOP` ends the session immediately and completely** (changed
2026-09-03): it is a session-end indicator, so ocbmd takes the identical `go_idle` teardown a lost
heartbeat takes — presence drops to 0 on `/tmp/host_present` in the same instant, the supervisor runs
its full wireless teardown back to IDLE and the phone disconnects. There is no longer a warm-reuse
grace; the only thing `CT_STOP` does differently from heartbeat loss is *not* send `SEV_HOST_GONE`
back (the host has already detached, and that frame would be the first thing the NEXT host reads).
The `CT_SUBSCRIBE` that follows gets `SEV_HOST_PRESENT` immediately, but the box holds the *flag*
raise until that GONE edge is `REARM_HOLD` (2 s) old, so a quit→relaunch landing inside one 1 Hz
supervisor sample cannot hide the teardown from it.
ocbmd tracks presence, runs a **10 s** heartbeat watchdog
(`HEARTBEAT_GRACE` — deliberately **widened from 3 s** per audit QC #428: expiry is maximally
destructive, and a macOS host can miss several ~1/s beats to App Nap or a brief USB stall without
the session being dead), and mirrors presence to **`/tmp/host_present`** — the cross-process signal
the supervisor reads to drive IDLE→projection→ARM / TEARDOWN. The config is held only for the
session and **never persists**; only pairing persists (disk-backed PeerStore).

**SETTIME / clock sync (no RTC battery).** The CPC200-CCPA has no RTC backup battery, so its
wall clock is bogus at every boot — yet CarPlay/AirPlay TLS pairing requires a valid clock. The
box's `sync_box_time.sh` (NTP) only works when there is an internet route, which the shipped
**OCBM-only** head-unit link does not provide. So `ocbm-host` **auto-pushes the host's wall clock
over CH_CTRL right after HELLO** on every connect, and the box applies it. This is the primary
clock source for the deployed design; NTP is a fallback for the rare connected case.

### Modes (a small, extensible state machine)

| Mode | Meaning |
|---|---|
| `PROJECTION` *(default)* | Full CarPlay path (committed model: box does pairing → forwards encrypted A/V + session key; app decrypts/decodes) |
| `CONSOLE` | Wire the accessory pipe straight to a root PTY; **no** MFi/radios/receiver. See [`../ops/01_RECOVERY.md`](../ops/01_RECOVERY.md) |
| `FIRMWARE_UPDATE` *(future)* | Self-hosted flasher — push a new rootfs/`mtd2` over the same pipe |
| `LOG_DUMP` / `FACTORY_TEST` *(future)* | Diagnostics |

Default is `PROJECTION`, so a stock/unknown host never lands in a shell by accident; only our host
explicitly requests `CONSOLE`. New modes are pure additions — no rewrite.

## Channels (v1)

| Id | Channel | Payload | Model |
|---|---|---|---|
| `0x0000` | CTRL | handshake / caps / session lifecycle / box→host status (the `CT_*` table above; **no stream open** — see §Self-describing streams) | all |
| `0x0002` | CONSOLE | raw PTY byte stream (root shell) | rescue |
| `0x0011` | FILE | `[type u8][…]` — verified host↔box file push / pull (binary deploy) | all |
| `0x0020` | VIDEO | box→host: main-screen video stream (key handoff + forward-encrypted frames; box seam `:9001`) | projection |
| `0x0021` | MEDIA_AUDIO | box→host: media-audio streams (box seam `:9002`) | projection |
| `0x0022` | ALT_AUDIO | box→host: voice-sink streams — telephony / speechRecognition / alert / default (box seam `:9003`, same seam framing as media) | projection |
| `0x0023` | METADATA | box→host: session metadata, **plaintext** (box seam `:9004`; `[u32 BE "META"][u32 BE len][marker][payload]` v2 — the magic lets the host resync after a truncated frame, audit Fix #17 — with `META_CMD 0x01` / `META_JSON 0x02` / `META_ARTWORK 0x03` / `META_CORNERMASK 0x04` `[u32 BE display_width_px][PNG]`, iOS's own `topLeftCornerMask`, docs/carplay/06_AV_PIPELINE.md) | projection |
| `0x0024` | ALT_VIDEO | box→host: the ALT / navigation (instrument-cluster) screen stream, decoded host-side on a **dedicated** decoder (box seam `:9005`) | projection |
| `0x0025` | TUNNEL | box→host: route A's tunnels to the phone's proxy (`setProxyParameters`), so the video the phone hands off is fetched over the phone's network (box seam `:9006`; `[u32 BE "TUNL"][u32 BE len][op][id][data]`, the metadata seam's shape). Ops `TUNNEL_OPEN 0x01` (host→box `[port u16 BE][the proxyUrl's host]`), `TUNNEL_DATA 0x02` (both ways), `TUNNEL_CLOSE 0x03` (both ways; box→host carries the reason), `TUNNEL_OPENED 0x04`. Host→box rides INPUT as `INPUT_TUNNEL 0x0B` `[op][id][data ≤ 16 KiB]`. The bytes are the host's TLS 1.3 PSK session with the proxy, so ocbmd read-gates this seam on its own queue and never drops a frame; carplayd connects a tunnel only to the phone's own address or a link-local one on its link (`receiver::tunnel`), never elsewhere on the box's network. Always on since OCBM 2.0; see "Route A" below (2026-11-11) | route A |
| `0x0030` | INPUT | host→box: **binary `INPUT_*` sub-frames** — `INPUT_TOUCH 0x01` (normalized u16 coords) / `INPUT_KEYFRAME 0x02` / `INPUT_MEDIA_BTN 0x03` (Consumer-Control HID uid 2) / `INPUT_COMMAND 0x04` / `INPUT_NAV 0x05` (D-Pad HID uid 3, `NAV_*`) / `INPUT_KEYFRAME_ALT 0x06` (re-IDRs the ALT/cluster stream **specifically**; a bare `INPUT_KEYFRAME` only re-IDRs main) / `INPUT_KNOB 0x07` (Knob HID uid 4) / `INPUT_TELEPHONY 0x08` (Telephony HID). `INPUT_COMMAND`'s payload is the `CMD_*` set — `CMD_REQUEST_UI 0x01`, `CMD_REQUEST_SIRI 0x02` *(deprecated, iOS ignores it)*, `CMD_SIRI_DOWN 0x03` / `CMD_SIRI_UP 0x04`, `CMD_NAV_START 0x05` / `CMD_NAV_STOP 0x06` / `CMD_NAV_CARD 0x07` / `CMD_NAV_APP 0x0A`, `CMD_LIMITED_UI_ON 0x08` / `CMD_LIMITED_UI_OFF 0x09`, `CMD_NAV_APPEARANCE 0x0B`, `CMD_NAV_ZOOM_IN 0x0C` / `CMD_NAV_ZOOM_OUT 0x0D`, `CMD_UI_APPEARANCE 0x0E` / `CMD_MAP_APPEARANCE 0x0F` / `CMD_NIGHT_MODE 0x10`, `CMD_VIEW_AREA 0x11` (`[cmd][index]` → `updateViewArea` for the MAIN display, refused if `/info` never declared the index; 2026-09-07), `CMD_REQUEST_UI_URL 0x12` (`[cmd][url…]`, UTF-8, no terminator, 1..=255 bytes → `requestUI{url}` on the MAIN screen, e.g. `maps:` / `nowplaying:`; empty, over-long or non-UTF-8 is refused with a log line; 2026-10-25, for the Carlink3 split-screen pane). ocbmd relays every sub-frame opaquely to carplayd; carplayd taps the iPhone HID devices for touch/media/nav/knob/telephony, dispatches `INPUT_COMMAND` as an AirPlay `/command`, and turns `INPUT_KEYFRAME` / `INPUT_KEYFRAME_ALT` into a `forceKeyFrame` on the event channel (main / `VideoStream.Alt1`). Constants are authoritative in `crates/ocbm-proto/src/lib.rs` | all |
| `0x0031` | MIC | host→box: mic-uplink PCM (S16LE at the CT_UPLINK-negotiated rate/ch); ocbmd relays to carplayd's mic-ingest seam → RTP uplink to the iPhone | projection |
| `0x0040` | MGMT | box management, request/response (the app's "CCPA" tab): host→box `MGMT_GET_INFO 0x01` / `MGMT_REBOOT 0x02` / `MGMT_FORGET_ALL 0x03` / `MGMT_FORGET_DEVICE 0x04` / `MGMT_RESTART_WIRELESS 0x05` / `MGMT_ENTER_NCM 0x06` (added 2026-09-03: box arms the persistent `/script/ncm_only` flag, drops any `/script/ocbm_trial` dead-man, ACKs, reboots into NCM maintenance mode; sticky — return over ssh with `rm /script/ncm_only; reboot`. Bench: `ocbm-host ncm`); `MGMT_INSTALL_CONFIRM 0x0A` / `MGMT_GO_STOCK 0x0B` (added 2026-10-28 for the one-file install, advertised as `CAP_INSTALL 0x100`; `MGMT_INFO` carries `"install":"trial"\|"confirmed"\|"final"\|"none"`. CONFIRM moves `/script/ocbm_mode` from `trial` to `confirmed`, and when that session ends, or at the next start if the power was cut first, the box removes the Carlinkit stack for good (`ccpa/installer/ocbm_finish.sh`), so only an app that shows the user "Go back to stock" for the rest of the session may send it. GO_STOCK, while stock is still kept, ACKs and runs `ocbm_revert.sh`, which restarts the box on stock firmware; status 1 in `final` or on a box without the one-file install. Bench: `ocbm-host install [vid pid] info\|confirm\|stock`); `MGMT_SET_POLICY 0x07` / `MGMT_CONNECT_DEVICE 0x08` (`CAP_PHONE_POLICY 0x40`); `MGMT_SWITCH_DEVICE 0x0D` `[ascii MAC]` (added 2026-11-01, `CAP_PHONE_SWITCH 0x400`: the device screen's Connect while another phone projects. With another phone's WIRELESS session live, btd ends it through the arbiter-preempt go-quiet teardown, pages the named phone, and for 45 s refuses every other phone so the dropped one cannot re-dial in first; idle or already that phone, it is a connect. Never ends a wired session. `MGMT_ACK` 1 = not a MAC, not bonded, or btd unreachable); `MGMT_WIFI_LINK 0x0E` `[1][link key 32][ssid_len][ssid][psk_len][psk]` (the hotspot mode), `[2][link key 32][band]` (mode `ap`, 27 Nov 2026: its ACK 0 carries the AP's name and passphrase) or no body (added 24 Nov 2026, `CAP_WIFI_LINK 0x800`: set up or remove the Wi-Fi link, below; ACK 0 = stored, applied half a second later beside the session that asked); `MGMT_WIFI_SCAN 0x0F` `[kind]` (added 30 Nov 2026, `CAP_WIFI_SCAN 0x1000`: the networks the adapter's station hears, answered with an `MGMT_ACK` that carries the list; kind `0x02` FORCE and status 5 `BUSY_AP` the same day, no new bit; "`MGMT_WIFI_SCAN`" below); box→host `MGMT_INFO 0x81` (with `"wifi_link":{"mode","state","channel","ap_channel"}` with no link or in the hotspot mode, `{"mode","state","ap_band","ap_channel","band_pending"}` in mode `ap`, and with a link stored a last key `"usb_only"`, below) / `MGMT_ACK 0x82` | all |
| `0x0042` | LOG | **box→host only:** the box's own logs, streamed live. Payload = one or more back-to-back entries, `[source u8][flags u8][seq u16 LE][unix_ms u64 LE][len u16 LE][text]`, packed up to a 4096 B payload per frame. Off until the host sends `CT_LOG_CTL`. See below | all |
| `0xF000–0xFFFF` | reserved: **experimental / vendor** | — | — |

### Proposed MGMT verbs — NOT assigned (2026-09-25)

Two verbs the Android host's Settings controls are waiting on. **No id is assigned and none may be
put on the wire until the box implements them**; the app hooks are capability-gated
(`OcbmClient.supportsPhoneDisconnect`, false on every box today). Problem, evidence and acceptance
tests: [../ops/04_OPEN_ITEMS.md](../ops/04_OPEN_ITEMS.md), "Host-app controls waiting on box verbs".

| Proposed | Direction | Payload | Semantics |
|---|---|---|---|
| `MGMT_DISCONNECT_PHONE` | host→box | *(none)* | Transport-aware. Wired: end the CarPlay session and soft-detach / re-attach the phone-facing USB gadget so iOS sees an unplug. Wireless: drop that phone's BT ACL + Wi-Fi session WITHOUT restarting the stack (not `wireless_down`). Both: a reconnect hold-off window, then `MGMT_ACK` 0/1. Advertised by a new `CAP_*` bit in `HELLO_ACK` so a host can enable its button. |
| `MGMT_CONNECT_DEVICE` | host→box | `[ascii MAC "AA:BB:.."]` | **Landed as `0x08`** (`CAP_PHONE_POLICY`), and `MGMT_SWITCH_DEVICE 0x0D` (`CAP_PHONE_SWITCH`) switches wireless phones; see the MGMT row above. |

### Media transport — committed model (encrypted forward + session-key handoff) — VALIDATED

In the committed architecture the box does the AirPlay **pairing** and derives the ChaCha20 keys, then
forwards the **encrypted** media untouched and hands the app the **ephemeral session key**; the app
decrypts + decodes. So the media that crosses OCBM is **ciphertext**, not decoded typed streams.

**Implemented + hardware-validated (2026-07-10; four lanes since).** Two VIDEO lanes — **`0x0020`
CH_VIDEO** (main, box seam `:9001`) and **`0x0024` CH_ALT_VIDEO** (cluster, `:9005`) — and two AUDIO
lanes — **`0x0021` CH_MEDIA_AUDIO** (`:9002`) and **`0x0022` CH_ALT_AUDIO** (voice, `:9003`). Each lane
is a byte stream of length-prefixed messages, **but the two families do NOT share a framing** — they
evolved separately, and a host must implement both.

**ocbmd does not preserve message boundaries.** It reads up to 64 KiB off the box seam and emits it as
one OCBM frame with `F_SOM|F_EOM` always set and the daemon-global `seq`. On the media channels the
OCBM flags and seq therefore say nothing about seam messages: reassemble by the seam length prefix
across frames — a 4K IDR is ONE message of several MB spanning many frames — and never cap a message at
`MAX_PAYLOAD`.

**Video lanes** (`receiver::session::forward_screen2`). Envelope
`[u32 BE len][SEAM_MAGIC "SEAV" 4B][marker u8]…`, `len` counting every byte after itself (magic
included). Two messages:
- key   — `[len=45]["SEAV"][0x00][key.output 32B][scid u64 LE]`
- frame — `[len=141+body]["SEAV"][0x01][seq u64 LE][hdr 128B][body]`

`hdr` is the plaintext `AirPlayScreenHeader`: `bodySize u32 LE @0`, `opcode u8 @4`, sync-sample
(keyframe) flag `hdr[5] & 0x10`. **opcode 1 = VideoConfig — `body` is plaintext avcC/hvcC: do not
decrypt it and do not advance the counter.** opcode 0 = VideoFrame: nonce = `[0,0,0,0]‖seq_le64`
**taken from the wire `seq` field**, AAD = the whole 128-B `hdr`, ciphertext‖tag = `body`. `seq` is the
iPhone's own per-VideoFrame nonce counter and advances on opcode-0 messages only; the box advances it
even for cluster frames it gates away, so **a host that increments a local counter instead of reading
`seq` desyncs permanently at the first gap and fails every Poly1305 tag thereafter** (the `ocbm-host`
#678 fix). A `seq` jump is the loss signal — resync the counter from it and request a keyframe.
`SEAM_MAGIC` is these lanes' only resync marker: on a torn message, scan forward for it and re-align on
`magic − 4`.

**Audio lanes** (seam framing v2). Envelope `[u32 BE len][SEAM_MAGIC "SEAV" 4B][marker u8]…` — the
SAME envelope as the video lanes, `len` counting the magic — with every message scid-tagged so
concurrent streams sharing the voice sink (telephony + alert) cannot clobber each other:
- `SEAM_KEY    0x00` — `[len=45]["SEAV"][0x00][key.output 32B][scid u64 LE]`  *(scid TRAILS the key here)*
- `SEAM_PKT    0x01` — `[len=13+pkt]["SEAV"][0x01][scid u64 LE][raw encrypted RTP datagram]`
- `SEAM_FORMAT 0x02` — `[len=21]["SEAV"][0x02][scid u64 LE][codec u8][rate u32 LE][ch u8][bits u8][audio_type u8]`
  (codec 0 PCM · 1 AAC-LC · 2 AAC-ELD · 3 OPUS — 4, mSBC, is retired; `bits` 16 for PCM else 0; audio_type 0 media ·
  1 telephony · 2 speechRecognition · 3 alert · 4 default · 5 compatibility — the PCM media
  fallback, split out of 4 so a consumer cannot misroute it by format alone; same values as the
  `:9003` `atype` table above)
- Marker `0x03` (`SEAM_PKT_PLAIN`, btd's unencrypted Bluetooth call audio) is retired. A host that meets
  an unknown marker skips the message by its length, as it always has.

The datagram is the iPhone's packet verbatim: `[12B RTP hdr][ciphertext][16B tag][8B nonce]`. Nonce =
`[0,0,0,0]‖pkt[len-8..]`, AAD = `pkt[4..12]` (ts‖ssrc), ciphertext‖tag = `pkt[12..len-8]`. **This lane
has no sequence and no counter** — the nonce rides every packet.

**CORRECTED 2026-09-03 — the audio lanes DO carry `SEAM_MAGIC` now.** Until this date they had no
magic and a torn seam could only re-frame by length plausibility, which did not survive a re-SETUP:
ocbmd replaces a seam producer without draining the old one, so the host's reassembly for that channel
could still hold a partial message when the new producer's `SEAM_KEY` landed mid-message and desynced
the lane for the rest of the session. Device-proven: 18 bogus `received audio key (scid=…)` lines, an
`audio format … 1469658167Hz 232ch`, and no media audio on 3 of 4 streams. Fixed by the magic above
(`receiver::session::seam_audio_key_msg` / `seam_audio_format_msg`, the `SEAM_PKT` write in the audio
thread) together with `F_NEW_SOURCE` (see the flag catalog above) telling the host to drop the stale
partial before appending — a host must accept a **pre-magic box build** by falling back to the legacy
`[u32 BE len][marker]` parse when the magic is absent on the first message of a seam buffer (macOS
`OCBMAVDecrypt.nextAudioMessage`, Android `AudioSeam.drain`).

Multibyte fields: seam length prefixes are **big-endian**; every other seam field (`seq`, `scid`,
`rate`, the screen header's `bodySize`) is **little-endian**.

The key handoff is **not one-shot**: the video lanes re-hand it on every seam (re)connect, the audio
lanes whenever a sink write fails (re-sending `SEAM_FORMAT` with it), so a late-joining or reconnecting
host consumer is never left keyless or format-blind. Note the trigger is the **box-local seam socket**,
not the OCBM channel — ocbmd holds its accepted seam across a host detach, so a host re-attaching to a
still-running session depends on the presence teardown/re-arm, not on a fresh hand. A Rust debug
receiver (`ocbm-host avdec`) validated the model live — hundreds of video frames + thousands of audio
packets, **0 auth failures** — on CH_VIDEO and both audio lanes; CH_ALT_VIDEO is exercised by the macOS
host only.

**All of the above is the `OCBM_FWD_ENC` (default-on) wire.** With `OCBM_FWD_ENC=0` the box decrypts
on-box and none of it applies: the video seam carries `[u32 BE len][Annex-B]` with no magic, marker, key
or seq, and the audio seams carry the legacy `:9002` bare-ADTS / `:9003` 11-byte-tag framing described
above. The two are wire-incompatible with no discriminator on the wire.
Media-port coordination is an open design item (see `../ops/04_OPEN_ITEMS.md` §Open design items).

Because the A/V channels are the **live-UI** path, ocbmd carries them on dedicated **per-stream**
queues (video / alt-video / audio) with **backpressure, not drop**: the poll loop only pulls a
stream's next seam chunk once that stream's queue has drained, so a slow USB/host propagates back
through the seam → carplayd → the iPhone's TCP screen socket. (That iOS then adapts its encode rate is
the design expectation, not a measured result.) **Video only:** `CH_MEDIA_AUDIO` and `CH_ALT_AUDIO`
share one **ungated** queue, because their source is RTP over UDP and there is no transport flow control
to propagate — a long host stall grows that queue to its cap and then drops whole frames, so in practice
`av_dropped` is an audio counter. On the video lanes the cap is unreachable by construction and is an OOM
backstop, not a drop policy (see [`../carplay/02_SESSION_LIFECYCLE.md`](../carplay/02_SESSION_LIFECYCLE.md)).

An early draft of this doc carried a *decoded* stream taxonomy (VOICE_AUDIO / DUCK / METADATA,
payloads lifted from the `carplayd` IPC contract) under ids `0x0022` / `0x0031` / `0x0040`. Those ids
have since been assigned to **real wire channels** (CH_ALT_AUDIO / CH_MIC / CH_MGMT — see the table
above), so the taxonomy is dropped from this spec to avoid the collision trap. What the host app
produces internally after decrypt/decode is an app-side concern, not an OCBM wire format.

### LOG channel (`0x0042`) — the box's logs, live

**Why it exists.** Everything the box knows about a failure it writes to a file in `/tmp`, and until
this channel the only ways to read one were a debug UART, an NCM/SSH route the shipped head-unit link
does not have, or a `FILE_PULL` after the fact. "What was the box doing when it dropped us" was
answerable only in a lab.

**`/tmp/box.log` is the box's universal log**, and the one the box OWNS: every daemon and script whose
output nothing else parses appends to it with `O_APPEND` (the run scripts redirect stdout/stderr there,
ocbmd's own included), and lines carry their own `[ocbmd]` / `[carplayd]` / `[sup]` prefixes. `/tmp` is
tmpfs on a 123 MB no-swap box, so it is a bounded **staging area, never storage**: the tailer
`ftruncate`s it back to 0 at the cap. The file is small by construction, which is why "stream from
offset 0" IS the backfill — everything since boot, with no separate dump opcode.

**Not everything could be funnelled into it.** `session_supervisor.sh` and `projection_up.sh` PARSE
the per-daemon logs as IPC — the pair-verify `grep -q`, the `tail -1` stall checks, `bound_logs`' own
reap list — so those files keep their own identity and lifecycle. The tailer follows them **tail-only**
and never writes to them; only source 0 is rotated. Sources:

| `source` | Name | Path | Policy |
|---|---|---|---|
| `0` | `box` | `/tmp/box.log` | **staged** — streamed, then `ftruncate`d at `cap_kb` |
| `1` | `carplayd` | `/tmp/carplayd.log` | tail-only |
| `2` | `carplayd_wl` | `/tmp/carplayd_wl.log` | tail-only |
| `3` | `iap2d` | `/tmp/iap2d.log` | tail-only |
| `4` | — | — | retired (`aa-bridge`); a client renders it as unknown |
| `5` | `rx-connect` | `/tmp/rx-connect.log` | tail-only |
| `6` | `bt` | `/tmp/bt.log` | tail-only |
| `7` | `radio_ap_dhcp` | `/tmp/radio_ap_dhcp.log` | tail-only |
| `8` | `radio_bt_attach` | `/tmp/radio_bt_attach.log` | tail-only |
| `9` | `rx-connect-wl` | `/tmp/rx-connect-wl.log` | tail-only |
| `10` | `wl` | `/tmp/wl.log` | tail-only (btd stdout) |
| `255` | `internal` | — | the tailer itself: rotation / restart notes and drop reports |

An **unknown source id is a display concern, never a reason to drop the entry** — a newer box may
follow sources a client has never heard of. Ids are fixed by agreement with the host apps; renumbering
would silently relabel every line a shipped client renders.

**Entry**, back-to-back, packed to at most `LOG_MAX_FRAME` = 4096 B of payload per frame:

```
off 0:  source  u8         ; the table above
off 1:  flags   u8         ; bit0 LOG_F_DROPPED, bit1 LOG_F_TRUNCATED, bit2 LOG_F_BACKFILL
off 2:  seq     u16 LE     ; per-channel entry counter, wraps; advisory ordering only
off 4:  unix_ms u64 LE     ; wall clock — bogus until CT_SETTIME lands (no RTC battery)
off 12: len     u16 LE     ; <= LOG_MAX_LINE (1024)
off 14: text    [len]      ; UTF-8 (lossy-converted box-side), NO trailing newline
```

- `LOG_F_TRUNCATED` (`0x02`): the source line was longer than 1024 B and `text` is its prefix.
- `LOG_F_DROPPED` (`0x01`): this entry is a **drop report**, not a line — `len` is exactly 4 and
  `text` is a `u32 LE` count of lines lost to the box's queue cap since the previous report, for the
  `source` named in the entry. Reports are **prepended** to the next frame, so a host renders the gap
  where it happened. A decoder must reject a `LOG_F_DROPPED` entry whose `len` is not 4, a `len` above
  1024, and a `len` past the end of the payload: entries are self-delimiting, so one tolerated bad
  length walks the reader off the end of every entry behind it.
- `LOG_F_BACKFILL` (`0x04`): this line was already on disk when the tailer (re)opened its source at
  offset 0 — the enable-time backfill, or any restart forced by an in-place truncation or a
  replaced/reaped file (§ above). Never set on a line the tailer read after that point. **Fixes a
  device-proven defect:** before this flag, a reconnect re-streamed the same history with a FRESH
  `unix_ms` each time (the same line looked like 5 different live events across 5 app launches),
  and a host had no way to tell backfill from live at all. A reader should render `LOG_F_BACKFILL`
  lines distinctly (dimmed / filterable) rather than as new activity.

**`unix_ms` write-time vs. read-time.** By default `unix_ms` is stamped when the tailer READS the
line, which collapses an entire burst written between two ticks onto the one millisecond it was
read at. A writer that knows its own wall-clock time may instead prefix the line itself with
`@<unix_ms> ` — ASCII decimal digits, then exactly one space, before the rest of the text (e.g.
`@1758382920123 [iap2] numeric-comparison code = 874736`). The tailer recognizes this convention on
any source, parses the digits as the entry's `unix_ms`, and strips the prefix from `text` before
encoding the entry; a line that does not open with it keeps the read-time stamp. Central Rust log
helpers that funnel a daemon's own log lines (`iap2d`, `bt-common`'s `sdp_server`/`ssp_agent`,
`btd`'s `main`/`bt_driver`/`control`/`sdp_client`/`reconnect`/`arbiter_client`,
`receiver`'s `iap_tunnel`) emit this prefix on every line; ocbmd's own `eprintln!`s into `box.log`
and the shell-script writers (`session_supervisor.sh`, `ocbm_boot.sh`, `radio_hal.sh` et al.,
and the retired `rx-connect`) do not, and stay read-time-stamped — deliberately:
this is a cheap `SystemTime::now()` in a handful of central Rust helpers, not a per-line shell pipe
in the supervisor, which is CPU-bound.

**Box-side discipline.** The tailer runs on ocbmd's single dispatch thread on the same `Instant`-gated
tick as the `/tmp/bt_phase` mirror (~250 ms), never blocks (`O_NONBLOCK`), and reads at most **8 KB per
tick across all sources** — round-robin, so a chatty file cannot starve the rest, with the leftover
budget handed to whoever still has data so one active source still gets the whole 8 KB. A source that
**shrinks** (in-place `bound_logs` rewrite) or is **replaced** (reaped and recreated — detected by
inode, one path `stat` per tick, rotating) restarts at offset 0 with a `source 255` note saying why; an
absent file is simply polled for. `CH_LOG` drains **below `CH_CONSOLE` and above the bulk queue**: a
diagnostic must never delay the control plane, A/V, or an interactive rescue console, but it must not
sit behind a 32 MiB file pull either. The whole log path is capped at 64 KiB of RAM; over it the
**oldest** pending entries are dropped and counted, because the newest lines are the ones describing
whatever is going wrong now.

**Cap enforcement runs whether or not a host is streaming** — an idle box with no host is where this
file spends most of its life growing. Disabled and over cap, the box `ftruncate`s `/tmp/box.log` to 0
and appends one `[log] rotated <N> bytes (not streamed)` marker with `O_APPEND`. (This is why ocbmd's
poll no longer blocks indefinitely when fully idle: it wakes at 2 s to run that one `stat`.)

### FILE channel (`0x0011`) — verified binary deploy

The box rootfs is a tiny jffs2 and the shipped head-unit link is OCBM-only (no NCM/SSH), so
deploying a rebuilt daemon otherwise means base64-over-UART, which drops bytes without hardware
flow control and silently corrupts. The FILE channel makes a binary deploy ride the reliable
accessory pipe instead. The **box** advertises `CAP_FILE` (`0x10`) in its `HELLO_ACK` caps.

One transfer is active at a time. Payload = `[type u8][…]`:

| Type | Message | Direction | Payload after the type byte |
|---|---|---|---|
| `0x01` | `FILE_OPEN` | host→box | `[mode u32 LE][path bytes]` — box creates `<path>.ocbm.part` |
| `0x02` | `FILE_DATA` | host→box (and box→host during a pull) | `[chunk bytes]` — box appends, updates a running CRC-32 |
| `0x03` | `FILE_CLOSE` | host→box | `[crc32 u32 LE][size u32 LE]` — box verifies, `chmod`s, renames |
| `0x04` | `FILE_ACK` | box→host | `[status u8][crc32 u32 LE][size u32 LE]` |
| `0x05` | `FILE_PULL` | host→box | `[path bytes]` — box→host retrieval, the mirror of push (below) |

**Pull flow:** the box validates the path like `FILE_OPEN` (absolute, no `..`) plus regular-file-only
and ≤ 32 MiB, then streams the file back as box→host `FILE_DATA` sub-frames — paced to the host's
drain rate, with a per-chunk stall deadline so a dead host can't wedge the dispatch loop — and
terminates with a `FILE_ACK` carrying (`FILE_OK`, crc32, size), which the host reassembles against
and verifies end-to-end; a bad path / open failure gets a single `FILE_ACK(FILE_ERR_OPEN|FILE_ERR_NOFILE)`.

`FILE_ACK.status`: `0` ok · `1` open failed · `2` crc/size mismatch · `3` no open file ·
`4` write/read/rename failed. The box acks `FILE_OPEN` and `FILE_CLOSE`; `FILE_DATA` is acked **only on
error** (silent on success, so the pipe stays full). On `FILE_CLOSE` the box compares the
end-to-end CRC-32 (zlib/IEEE, matches `python3 -c "import zlib;…"`) and byte count, `fchmod`s to the
requested `mode`, then **atomically renames** the temp onto the final path — a mismatched or aborted
transfer leaves neither a half-written binary nor a stale non-executable one. `mode` carries the
exec bits (e.g. `0o755`), which fixes the long-standing "deploy dropped the +x bit → unbootable
rcS" gotcha. This is the incremental, always-available cousin of the `FIRMWARE_UPDATE` mode below.

## The Wi-Fi link: the same stream over TCP (branch `wifi-link`, 24-28 Nov 2026; not benched)

The OCBM byte stream can also ride TCP, beside or instead of USB, behind OCBW v1 (`crates/ocbm-link`, its header is
the spec): a pre-shared-key handshake (HMAC-SHA256 proofs, the host first), HKDF-SHA256 direction keys,
ChaCha20-Poly1305 records, an empty record as the keepalive after 1 s of silence, and a dead link after 6 s with nothing
received; the box also ends a link when a send to the host has moved nothing for 6 s. 6 s since 1 Dec 2026, was 3 s (the
owner's decision; Carlink's own rule is the same 6 s): a head unit's own Wi-Fi scan takes its radio off the link's
channel, and on the 30 Nov and 1 Dec benches nothing got through for 3.4 to 4.6 s after the box's last record (5.6 s
with that record a keepalive's second earlier), so a link that is really gone is noticed 5 to 6 s after it went
(`ocbm_link::DEAD_AFTER`). The 32-byte link key is made by the host and handed over once with `MGMT_WIFI_LINK`, over
whatever session it has. The box takes one host at a time over either transport (the first it takes holds the box
against Wi-Fi hosts until it leaves or is silent for 10 s; a USB host's frame always takes it at once, from a Wi-Fi
holder too, and no USB frame is ever dropped; where the accessory driver serializes reads and writes, USB is read on a
thread whose read is issued afresh every 10 s and after any failed read, ADDENDUM 7), and with no link set up behaves as
2.7.1. Two modes:

The hotspot mode (24 Nov 2026; retired 27 Nov, restored 28 Nov): the adapter joins the phone's Personal Hotspot as a
Wi-Fi client, the head unit on the same hotspot. Set up with `MGMT_WIFI_LINK` version 1,
`[0x0E][1][link key 32][ssid_len][ssid][psk_len][psk]` (psk the 64 hex digits of the hotspot's WPA key, worked out on
the head unit; a passphrase or empty are taken too; the key alone, `[ssid_len 0][psk_len 0]`, is the bench's "key, no
hotspot"), `MGMT_ACK` status 0 `[0x82][0x0E][0]`, status 1 malformed or not stored. The box listens on its station
interface's address only (port 7020) and advertises `_ocbm._tcp` there (TXT `id` = an HMAC of the key). One radio
serves the hotspot and the adapter's own AP, so the AP starts on the channel the station holds the hotspot on, never a
radar channel (ADDENDUM 6), 20 MHz at 2.4 GHz; the adapter's own session with no host first waits up to 4 s for the
station's look at power-up and takes the channel it heard, else the hotspot's last, and starts again once on the
hotspot's channel when it is heard elsewhere (ADDENDUM 9). MGMT_INFO's `wifi_link` is
`{"mode":"hotspot","state":"joining"|"joined"|"linked"|"unsupported","channel":C,"ap_channel":A,"usb_only":false|true}`,
the hotspot's `channel` beside the `ap_channel` the AP runs on (`usb_only` below). The hotspot with its name hidden
(ADDENDUM 11): an iPhone's Personal Hotspot hides its name whenever the phone's hotspot screen is not open, which in a
car is nearly always; the adapter looks for it by its name (a probe a hidden hotspot answers) and also by its address,
which it remembers from each join and each time it hears the hotspot by name. In plain words, for owners: the adapter
finds and joins your hotspot while its name is hidden by asking for it by name, which the phone answers; the remembered
address only lets it recognise the hotspot's beacons, which carry no name, and a hotspot that comes back under another
address is found by name all the same (its hotspot screen open or not), the adapter then remembering the new address.
Setting the Wi-Fi link up again forgets the old address. Since 2 Dec 2026 the AP that follows the hotspot onto another
channel than its own is named for that channel (`CarLink-xxxx-Ch6`, the same passphrase; the plain name everywhere
else), and a phone that does not join it within 35 s of its 0x5703 has the adapter give the link up: the station
stops, the AP comes back as with no link and the phone is paged again, so a host linked over the hotspot loses its
link and goes to USB by its own rules (Carlink only through its USB bridge; without the bridge it keeps looking on
Wi-Fi). MGMT_INFO then reads `"state":"joining"`, `"channel":0` and the AP's own `ap_channel`; a host's `CT_STOP` or a
new `MGMT_WIFI_LINK` tries the link again, and so does the box by itself when no host has subscribed on any transport
within 60 s of the link being given up (3 Dec 2026): the station joins again and the box gives the link up no more
until its next start or a new `MGMT_WIFI_LINK` (docs/wireless/01_BT_AND_RADIO.md, "The hotspot mode's fallback";
neither has run on hardware yet). `/script/wifi_sta.sh` (the station keeper) and ocbmd `src/wifi.rs`, `src/wpa.rs` have
the rest.

Mode `ap` (ADDENDUM 24 of the hand-off plan, 27 Nov 2026): the head unit joins the ADAPTER'S OWN access point, the one
the phone's CarPlay uses; no hotspot, no station, no supplicant. Set up with `MGMT_WIFI_LINK` version 2,
`[0x0E][2][link key 32][band]`, 35 B exactly, band `0x02` = 2.4 GHz (channel 6, 20 MHz) or `0x05` = 5 GHz (the AP's
own non-DFS channel, 36 on the factory file); its `MGMT_ACK` status 0 carries the AP the head unit joins,
`[0x82][0x0E][0][ssid_len][ssid][pass_len][pass]` (the adapter's name and the AP's WPA2 passphrase: never in MGMT_INFO
or a log); status 1 = malformed, or the AP not nameable yet (try again in a moment). A box without mode `ap` refuses v2
(status 1). The box listens on the AP's own address on the AP's interface only (`wlan0`, the uAP on the IW416), port
7020, and advertises `_ocbm._tcp` there; the head unit finds it at the network's DHCP server address (udhcpd hands no
router). The AP is up from power-up and between phone sessions; a first set-up, a new mode or a new band restarts it on
the band at once (the phone's CarPlay drops and comes back), and a new key, mode or band closes a Wi-Fi host's link
after the ACK. A band changed while a mode-ap link exists is ON TRIAL (the owner's decision of 27 Nov 2026): unless a
Wi-Fi host completes the OCBW handshake on the new band within 180 s of the change's apply (or of the box's next start,
which gives it the whole time again), the box goes back to the band before by itself (docs/wireless/01_BT_AND_RADIO.md,
"A band change on trial"); a mode change (from the hotspot mode) is no band change and has no trial. MGMT_INFO's
`wifi_link` is `{"mode":"ap","state":"off"|"up"|"linked","ap_band":"2.4"|"5","ap_channel":N,"band_pending":false|true,"usb_only":false|true}`
(`band_pending` true while a change is on trial; `usb_only` below). With no link,
`{"mode":"off","state":"off","channel":0,"ap_channel":N}`. The set-up network (below) runs on 2.4 GHz channel 6 for
head units that see no 5 GHz network.

Where the accessory driver serializes reads and writes, a USB host's `CT_HELLO` restarts `ocbmd` for one start that
takes USB hosts only (a USB read waits holding the lock every write needs, so no USB reader runs beside Wi-Fi hosts),
and so do USB frames with no `CT_HELLO` that keep coming, each within 2 s of the one before for 3 s: a host whose
session outlived an `ocbmd` relaunch beats on with no `CT_HELLO`, and subscribes again at the `SEV_HOST_GONE` the
USB-only start answers a beat with. Any other USB frame is set aside (1 Dec 2026: a `CT_STOP` or a heartbeat left
over from before a start sent the adapter straight back to USB only, and TCP 7020 never stayed open), so a new host
comes by its `CT_HELLO`, repeated until the `HELLO_ACK` as every host does (`wifi: a USB host's HELLO
(nonce=0x...) N s into this start; restarting for one USB-only start`, or `wifi: USB frames that keep coming with no
HELLO (N in S s, M set aside): a live USB host; ...`). That start takes no Wi-Fi host: TCP 7020 is closed and
MGMT_INFO's `wifi_link` says `"usb_only":true`. It goes back
to Wi-Fi hosts by itself (30 Nov 2026; the truck that day stayed USB only for the rest of each boot after one fall-back):
once its USB host has said `CT_STOP` and no USB frame has come for 10 s, with no host's session up, `ocbmd` starts again
taking Wi-Fi hosts (`wifi: USB host quiet for N s: back to Wi-Fi hosts`); likewise when no USB host speaks in the first
10 s of that start. A USB host that is there keeps the start USB only, silent or not, until its own `CT_STOP` (from its
`CT_HELLO` or `CT_SUBSCRIBE`; a heartbeat lost past the grace ends its session but sends nothing back), so a host that
comes back over USB pays one restart, as at power-up. The start it goes back to is a Wi-Fi-mode start; after its USB
host's `CT_STOP` (Carlink's display off, Close app, Reset connection) it begins no session without a host (the owner's
decision of 30 Nov 2026: M2, below, would page the phone into CarPlay with nobody watching for up to 180 s of a stop).
Bluetooth stays as between sessions, no phone is paged, and a host's `CT_SUBSCRIBE` starts that host's session
(`wifi: back to Wi-Fi hosts after the USB host's CT_STOP: no session without a host this start ...`; ocbmd's
`/tmp/ocbmd_back_after_stop`, written as the USB-only start exits, taken at the next start). The restart a link set up
over USB on such a driver waits for, which after its host's `CT_STOP` comes first, does the same. With no USB host in
that start, or one whose heartbeat stopped, the start it goes back to begins the adapter's own session as a power-up's
does. The USB transport dropping restarts `ocbmd` too, in Wi-Fi mode. On a driver whose read waits for the host, an
alarm (SIGALRM, its handler a no-op) ends that read at the 10 s mark; it is set only while the USB host is away. A host
that finds the adapter USB only should keep looking on Wi-Fi for 20 s after its own `CT_STOP` (the restart takes up to
about 14 s). MGMT_INFO's `wifi_link` ends, with a link stored, in `"usb_only":true|false`: true while this start takes
no Wi-Fi host (that USB-only start, a link set up over USB on such a driver, which takes effect at `ocbmd`'s next start,
or a listener that could not start); with no link there is no such key. Read it leniently: a box before 30 Nov 2026
sends none.

2.4 GHz on the IW416 (ADDENDUM 29, 28 Nov 2026): its firmware's energy detect read every 2.4 GHz channel busy on this
board, so nothing was sent at 2.4 GHz, AP or station; with a link set up the box turns it off before the first 2.4 GHz
use of each driver load (`ocbmd edmac`; docs/wireless/01_BT_AND_RADIO.md, "The IW416's 2.4 GHz energy detect"). Nothing
of it is on the wire. Energy detect is a regulatory requirement in ETSI countries: this build turns it off whenever a
Wi-Fi link is set up, shipped as is by the owner's decision of 1 Dec 2026 (OCBM serves vehicles in the United States
only, with no regional variants). (A round-2 box, 27 Nov, answered every v1 with `MGMT_ACK` status 2 and removed a
hotspot's link file at its start; status 2 is no longer sent.)

With a link set up the adapter also starts its CarPlay session at power-up with no host, video parked, and a host
attaches to it at SUBSCRIBE (M2; not at the start after a USB host's `CT_STOP` on a serializing driver, above). At that
attach, and when the same host comes back over a running session (its link lost within the heartbeat grace), the box
sends one live `CT_PROJ_MODE` (no `F_REPLAY`) right after its replayed one, and replays on CH_METADATA what the phone
said on the metadata seam meanwhile, kept in Wi-Fi mode only (`src/meta.rs`: the latest now-playing, route guidance,
maneuver, lane, call, location and vehicle-status records, the corner mask and the artwork; not the command plists or
route A's `dataStream` requests), as the seam's own records and at a record boundary of the channel's stream; a host
takes them as the phone's, and one it already had changes nothing. ocbmd `src/wifi.rs`, `src/mdns.rs`, `src/meta.rs` and
`src/edmac.rs`, and the Wi-Fi link section of docs/wireless/01_BT_AND_RADIO.md, have the rest; the hand-off notes of
24-28 Nov hold the contract with Carlink.

First set-up with no USB (M3, `src/setup.rs`, not benched): **OFF in OCBM 3.0.0** (the release review's R1, 2 Dec 2026,
with the owner's decision that day that the first Wi-Fi set-up needs USB). As built it was on by default and an open
door: first-come trust over an exchange nothing authenticates (the set-up code below is no proof against a stranger), so
anyone in radio range of a never-used adapter could store a link key of their own and then hold the box (the console,
file pushes, updates). So every OCBM start writes `/etc/ocbm/wifi_setup_off` before ocbmd starts
(`ccpa/installer/ocbm_dispatch.sh` `setup_lock`: a fresh install's first start, an update's first trial start, every
start after), which `setup::wanted()` reads first, so ocbmd offers nothing; `radio_hal.sh setup_ap_on` refuses at its
gate while that file is there, and where it is not unless the bench switch `/etc/ocbm/bench_wifi_setup_off` reads `off`
(the developer's way back on, never offered to owners: docs/ops/02_TESTING.md, "The set-up network (M3)"). A go-back to
stock and the stock restore remove the file with the link's (stock reads none of them); OCBM's first start after an
install writes it again, and an update's rollback leaves it. What follows is the network as built, for that bench and a
later release. An adapter NEVER USED (no link, no host's HELLO ever taken on it, no bonded phone, no kept host config,
no update record) offers, 20 s after ocbmd's start if no host has spoken
and for 10 minutes, a set-up network `CarLink-Setup-xxxx` (public WPA2 passphrase `carlinksetup`, client isolation)
and, on 192.168.43.1:7021, OCBS v1 (`crates/ocbm-link`): each side's P-256 point (65 B uncompressed) behind
`"OCBS" 0x01`, the host first; HKDF-SHA256 over the ECDH X with both points as salt; then OCBW records. One client at a
time, 5 s in all for the exchange, its first record within 6 s (the dead link's figure; 3 s before 1 Dec 2026), 180 s in
all from the exchange's end to `MGMT_WIFI_LINK`, whatever the window's state. The session carries `CT_HELLO` (answered
`HELLO_ACK` with `CAP_WIFI_LINK` alone) and `MGMT_WIFI_LINK` with a body, nothing else: anything else closes it. A
set-up link never holds the box and is no host (no queue, sequence, instance or install record of a host's changes). The
window ends after one set-up, at its 10 minutes (a session in progress then finishes within its own 180 s: no new
client, the set-up network up until that session ends), at a USB host's first frame (where the driver serializes reads
and writes, its `CT_HELLO` or its frames that keep coming, as above: a heartbeat or a `CT_STOP` alone ends nothing), or
after 5 sessions in it that showed a code and set nothing up (then until the next power-up). Before 3.0.0
`OCBM_WIFI_RESET` on a stick also offered it again on a used adapter (it removed the `host_seen` record and left
`/etc/ocbm/wifi_setup_once`); since 3.0.0 it removes the link alone (and a leave an earlier build wrote), and on the
bench the leave is written by hand. On the NXP IW416, the radio OCBM ships on, it could not have worked anyway, and
was silent only by that accident: the set-up network runs on 2.4 GHz channel 6 with no link set up, so without the
energy-detect fix (above), and that radio then sends nothing at 2.4 GHz, not a beacon (docs/wireless/01_BT_AND_RADIO.md,
"The IW416's 2.4 GHz energy detect"; M3 itself never benched); a Realtek RTL8822CS unit, which the installer also
accepts (0xc822), would have put it on the air. Every first set-up goes over USB: Carlink 4.00 hides its "Set up over
the adapter's Wi-Fi" row (`SETUP_NETWORK_OFFERED = false`), and its README says the first set-up needs USB. That USB is
Carlink's USB bridge, or USB direct: Carlink's own `UsbManager.requestPermission()`, whose prompt the GM head unit shows
(the owner's truck, 3 Dec 2026, Carlink 3.37: Android asked once, the link was set up over that session, then CarPlay
ran over Wi-Fi with no USB).

The set-up code (ADDENDUM 5 of the hand-off plan, 24 Nov 2026; not benched): 4 decimal digits, zero-padded, of the first
4 bytes of SHA-256(`"OCBS v1 code"` | host_pub | box_pub) read as a big-endian u32, modulo 10000
(`ocbm_link::setup_code`; with the fixed points of the crate's tests the code is `2092`, and `3978` with the points
swapped). No wire change: both sides hold the transcript when the exchange ends. Carlink shows it; once the set-up
link's first record opens, the box names its Bluetooth controller `CarLink code NNNN` (local name and EIR) and keeps it
discoverable (inquiry scan, no page scan) until that session ends for any reason, then puts its own name and policy
back: the controller only, never `/etc/carplay_ident` or any file on flash (btd's armed state shows it,
docs/wireless/01_BT_AND_RADIO.md, "Between host sessions: armed"). A second session in the window shows its own code.

What the set-up code is for: it lets the driver see that Carlink is talking to THEIR adapter (not a neighbour's adapter
in its own set-up window, not a stale network). It is NOT proof against an attacker in radio range who also fakes a
Bluetooth name: a Bluetooth name is not an authenticated channel. First-come trust within the window stays the security
model; the code is a check against mistakes.

### `MGMT_WIFI_SCAN` (`0x0F`): the networks the adapter's station hears (30 Nov 2026; not benched)

For the hotspot mode's set-up: the driver picks the hotspot from a list the ADAPTER heard, so Carlink needs no Android
permission (the owner, 30 Nov 2026). Only on a box whose `HELLO_ACK` carries `CAP_WIFI_SCAN 0x1000`, over a host's
session on USB or the Wi-Fi link alike (a USB-only start too); never on a set-up link (M3), whose `HELLO_ACK` carries
`CAP_WIFI_LINK` alone and which any verb but `MGMT_WIFI_LINK` closes. **Not supported:** a box without the bit (every
build before 30 Nov 2026) sends nothing back for an unknown verb (ocbmd's `handle_mgmt` passes it by), so the request
only times out: gate on the bit, never on a timeout. Kind `0x02` FORCE and status `5` BUSY_AP (below) came the same day
with no bit of their own: no firmware with `CAP_WIFI_SCAN` and without them ever shipped.

Request, 2 B exactly: `[0x0F][kind]`, kind `0x00` LAST, `0x01` FRESH or `0x02` FORCE. Reply, always one `MGMT_ACK`, the
list after its status as in `MGMT_WIFI_LINK` v2's:

```
[0x82][0x0F][status u8][age u16 LE][count u8], then count entries of
[name_len u8 1..32][name][freq u16 LE, MHz][signal i8, dBm][security u8][flags u8]
```

- `status`: `0` OK; `1` BUSY, a FRESH could not run now: something short is under way on the radio (below, each with
  what ends it): ask again in a few seconds; `2` FAILED, the last FRESH's scan failed or did not end, or the request was
  malformed (any other length or kind: no list, nothing starts); `3` NO_RADIO, this adapter has no station to scan with
  (one wireless interface, no mapped radio backend, no supplicant), for the boot; `4` SCANNING, a FRESH's scan is under
  way; `5` BUSY_AP, a scan is refused only because the CarPlay access point holds the station's interface (with no link,
  the key alone, or a link set up while that AP served its session): a FORCE scan works, at the cost of restarting
  CarPlay (below). A FORCE's outcome is a FRESH's (FORCE below; "FRESH" in this section covers both unless it says
  otherwise). Since 1 Dec 2026 (the owner's decision) Carlink sends FORCE itself whenever a Refresh meets `1` or `5`.
- `age`: how many seconds ago the OLDEST entry of the list was heard, at most `0xFFFE`; `0xFFFF` with no list (none
  heard since ocbmd started, or not known).
- The entries, `count` of them, at most 32, one per NETWORK NAME: the adapter collapses duplicates (a name on several
  access points or on both bands is one entry: `freq`, `signal` and `security` of its strongest sighting, `flags` from
  all of them) and leaves hidden networks out (an empty name, or all NUL); the strongest first, equal signals in the
  order the supplicant's table holds them; the 32 strongest names when it heard more. Worst case 6 + 32 × 38 = 1222 B, one frame on either
  transport (OCBM's payload limit is 65,536 B over USB and over the Wi-Fi link, whose OCBW records carry 64 KiB).
  - `name`: the bytes on the air, 1 to 32, not necessarily UTF-8. `MGMT_WIFI_LINK` v1 takes only a UTF-8 name (status 1
    otherwise): a name that is not can be listed, not set up.
  - `freq`: the strongest sighting's channel as its centre frequency in MHz: 2412-2484 is 2.4 GHz, 5170-5885 is 5 GHz.
  - `signal`: dBm as the station's supplicant reports it (`level`), signed (`-40` strong, `-85` weak), clamped to
    -128..127; Android's -100..-55 scale applies as it is.
  - `security`: `0` open; `1` a password network the station joins: WPA2-PSK, also WPA/WPA2 and WPA2/WPA3 mixed, and
    WPA-PSK; `2` one it cannot join: WPA3-only (SAE), 802.1X, WEP, OWE. The station's supplicant is built WPA2-PSK only
    (no SAE, `tools/build_wpa_supplicant.sh`) and `wifi_sta.sh` writes its network as `psk=` (the PBKDF2 hash, or a
    passphrase) or `key_mgmt=NONE`, the supplicant's defaults otherwise.
  - `flags`: `0x01` the hotspot the link holds (the hotspot mode; the name byte for byte); `0x02` heard on 2.4 GHz;
    `0x04` heard on 5 GHz. Other bits are 0; ignore any.

LAST never scans. It is answered at once (within 3 s when it reads the station's results): status `4` while a FRESH's scan
runs, else the outcome of the last FRESH (`0` with none since ocbmd started). Its list: in the hotspot mode, unless a
FRESH's list is under 60 s old, what the station already knows, read from its supplicant: the station keeper's looks
(every 20 to 60 s while it is not joined) and the supplicant's own scans, which it keeps up to 3 minutes; otherwise the last
FRESH's list however old (in ocbmd's RAM: gone when ocbmd starts again), or none.

FRESH starts one scan of every channel the station's driver offers on both bands (no channel list: the radar channels
are listened to) and answers at once: `4` started (or one under way already: never two), `0` with the last FRESH's list
when that scan ended under 10 s ago (no new scan), `2` when it could not be started at all. Whether the radio lets it
scan is the adapter's scripts' to say, a moment later: BUSY (`1`), BUSY_AP (`5`) and NO_RADIO (`3`) come as LAST's
status, usually within half a second (as built on 30 Nov 2026; a host that takes every status from either reply needs
nothing else). Its outcome: ask LAST about once a second while it says `4`. The scan ends within 40 s of the FRESH (most
in about 10 s: not measured), and LAST then says `0` with the list that scan heard (its age a few seconds), or `1`, `2`,
`3` or `5`. Not one delayed reply: Carlink's MGMT lane takes one request at a
time, waits 5 s for an answer and 10 s for the line, a full scan can outlast both, and the scan itself can drop a Wi-Fi
link (below); the lane's other long jobs (`MGMT_UPDATE`, `MGMT_WIFI_LINK`'s apply) answer at once and are followed the
same way.

BUSY, when a FRESH would meet something short under way, each ending by itself: a CarPlay session starting
(`/tmp/session_healthy` not 1, and a phone in its Bluetooth phase (`/tmp/bt_phase` 1 to 6) or handed the AP
(`/tmp/carplay_transport`), or a host's or the adapter's own session raised `/tmp/host_present` under 40 s ago, by the
uptime ocbmd stamped then: the station keeper's own quiet, over once the session streams or fails, the host's rule after
40 s); a radio bring-up holding the wlan lock (an AP's start, the boot preload, the set-up network's, a forced scan's
restart: seconds, the longest about 25 s); the set-up network on the station's interface (ocbmd ends it at a USB host's
first frame); in the hotspot mode, hostapd starting (the AP layer's start, about 12 s, 25 s with its one retry), the
keeper's pause for a CarPlay start (as the quiet above), a join under way (two of the keeper's passes, 4 s), or the
keeper or its supplicant not up (its start or restart: the keeper before stops within 30 s, usually 2 to 4 s; with none
running, ocbmd's watch, a look every 10 s, starts one). A FORCE is not held by
the CarPlay start's quiet or the keeper's pause (1 Dec 2026), only by the others, and by a call (below). Since 1 Dec 2026
no state answers `1` for as long as a session runs: before, a FRESH said `1` for the whole session wherever the CarPlay AP
held the station's interface with a link stored (the key alone, a link set up while that AP ran) and wherever a link's AP
served its session on as its link was removed (the owner's truck, 1 Dec: every Refresh `1`, for good).

**BUSY_AP: the CarPlay AP holds the station's interface.** An adapter with no link runs its AP as 2.7.1 does, on the first
wireless interface, the station's `sta0`; the other, `wlan0`, is the driver's uAP interface, and the IW416's factory moal
(437.p20) will not make it a station: its `woal_cfg80211_change_virtual_intf` says "Skip change virtual intf type on
uap", and nothing on the adapter can add an interface. That AP is up from a host's arrival to its departure whenever
wireless is on, phone or no phone (the supervisor raises it beside Bluetooth as the host comes, `ap_enabled` about 1.2 s
after), so with no link a FRESH meets it for the whole of a host's session over USB: the first set-up's usual state. The
same AP holds `sta0` with the key alone stored (no hotspot, no mode `ap`), and when a hotspot or mode `ap` is set up while
it serves a session (the session keeps it until its end). There a FRESH's outcome is `5` (the first build of 30 Nov said
`1`; the key alone and a link set up meanwhile said `1` until 1 Dec), and only when a FORCE could scan: an adapter with no
station to scan with says `3` there, as it does with no AP up. Which interface the AP serves is read from the
configuration it runs (its `interface=`), never inferred from the link: FRESH scans beside an AP on `wlan0` (mode `ap`'s,
the hotspot mode's, or a link's AP that serves its session on after the link was removed, 1 Dec 2026), and with no AP up
(`wireless: false`, the radios inhibited, a wired session holding them). Moving the no-link AP to `wlan0` too would make a
FRESH work in every state, at the cost of changing every no-link adapter's radio from 2.7.1's (the owner's decision; not
built).

FORCE (`0x02`; the owner's decision of 30 Nov 2026, "Option B"; since 1 Dec, the owner's: "I would rather supersede the
existing connection and interrupt CarPlay than cause confusion to the user on why it's busy", so Carlink sends it on any
Refresh that meets `1` or `5`, and no "Scan anyway" step). It answers as FRESH does (`4` at once, `0` with a list under
10 s old, `2` when nothing could start), and its outcome is polled with LAST the same way. In every BUSY_AP state it takes
the AP down (mode `ap`'s too), scans every channel on both bands with its own supplicant on `sta0` (FRESH's no-link
path), then brings the AP back exactly as a normal session start does, where it belongs then (no link or the key alone:
on `sta0`, 2.7.1's; a hotspot stored: on `wlan0` following the station, whose keeper starts its supplicant once the scan
is over; mode `ap`: on `wlan0` on its band), so the phone's CarPlay reconnects by itself: the phone's CarPlay session is
ended first, by the session's normal teardown (as `MGMT_RESTART_WIRELESS` ends it), so the phone is not left on a network
that went away; the bonded phone is paged again at once by the session's start, its defaults unchanged. The host stays
connected throughout and sees the phone's session end and start again through the usual messages (`CT_PROJ_MODE` to none
and back, `CT_BT_PHASE`, the video's new key), as after Restart wireless: nothing of it is an adapter fault. CarPlay is
gone for about 15 to 20 s (as built: "Where it scans", below). If the scan fails, the AP comes back all the same. In any
other state FORCE is FRESH, except that the CarPlay start's quiet and the keeper's pause do not hold it (a start under
way may stall for the scan's seconds, or restart with it): it never takes down an AP a scan can run beside, and never
touches the hotspot mode's or mode `ap`'s arrangement. FORCE is never implied: a FRESH in a BUSY_AP state still ends in
`5`.
During a call, as far as the adapter can tell (the head unit's microphone stream to the phone open: a call from dialling
or answering to its end, and Siri), a FORCE in a BUSY_AP state ends in `1` and nothing restarts, until the call ends (the
owner's rule of 30 Nov, kept on 1 Dec); a call still ringing opens no such stream, which the adapter cannot see, so a host
sends no FORCE while it shows any call.

Where it scans. ocbmd runs `/script/wifi_sta.sh scan fresh|force|last` (`force call` while the head unit's
microphone stream to the phone is open, carplayd's `uplink on`) and reads its stdout through a pipe: the list as
`ocbmd wpa ... list` prints it (`L`, the age as u16 LE, then the list as above) or a word, `busy`, `busy_ap`, `none`
or `failed`.
The hotspot mode: that entry takes the seam's wlan lock (busy when it is held) and asks the running station keeper
through `/tmp/wifi_scan_ask` (a number; its answer in `/tmp/wifi_scan_done`, the number and `ok`, `busy` or `failed`,
30 s at most), which scans between its own steps, so no look, pause or join of its own meets it (a join under way
finishes first). Its supplicant probes for the stored hotspot by name in that scan too (`scan_ssid=1`: wpa_supplicant
adds it to a manual scan itself), so a hotspot with its name hidden is listed. A FORCE there asks the keeper with its
word (`<number> force`), which its pause for a CarPlay start does not hold (1 Dec 2026). Where the CarPlay AP still holds
the station's interface (raised before the hotspot was set up: the keeper waits for it to go, with no supplicant of its
own), a FRESH answers `busy_ap` and a FORCE goes to the seam's forced scan below; its keeper waits for the scan's control
directory as for any scan of the seam's, then starts its supplicant. With no hotspot set up (no link, the key alone, mode
`ap`): `radio_hal.sh wifi_scan`, under the wlan lock: this unit's driver loaded if it is not (it stays loaded, as after a
session), the station's interface (`sta0` on the IW416) up, a supplicant of its own with no network and a control socket
of its own, one scan, its list, then that supplicant stopped and the interface down again if it was down. A keeper's
station still up there (its DHCP client and supplicant, the link removed a moment ago and the keeper not yet stopped:
1 Dec 2026) is stopped first, never a second supplicant beside it. FORCE in a BUSY_AP state, as built (30 Nov 2026,
every such state since 1 Dec; not benched): under that wlan lock, held to the end, the
verb writes `scan` into the supervisor's restart flag (`/tmp/wireless_restart`, the one `MGMT_RESTART_WIRELESS` sets),
which the supervisor takes within its 1 s tick and answers with the session's normal teardown (btd and carplayd
SIGTERMed, 1 s, SIGKILL; then the AP step, which waits for this lock; then Bluetooth down); the verb waits for btd to
be gone (0.3 s at least, 4 s at most: btd's own exit stops the carplayd it spawned and waits for it, and the teardown
SIGKILLs carplayd before btd), makes the scan's control directory (a keeper waiting to start waits for it), takes the AP
down with that step's own function (mode `ap`'s too, which that step leaves up), scans as above, lets the lock go; the
teardown's AP step then finds nothing up, Bluetooth goes down, and the supervisor brings the session up as soon as the
teardown is over (Bluetooth up, btd paging the bonded phones at once, the AP from its configuration beside it). No
supervisor taking the flag within 5 s: `1`, the flag taken back, nothing done. From the timings in the code: the
picture goes within about 1 s of the FORCE (the supervisor's tick); the session's daemons are gone about 1 s later; the
AP is down for the scan's time plus about 2 s (the scan's own time, 4 to 10 s, not measured); the phone is paged again
about 2 s after the scan (the teardown's end, then Bluetooth's DOWN/UP), and the picture comes back about 6 to 7 s
after that page, as at a cold start (21 Nov bench: page to first frame 5.5 to 7.3 s on a clean connect). About 14 s in
all with a 4 s scan, about 20 s with a 10 s one; a phone that answers its page late, or another bonded phone answering
first, takes longer, as at any start.

The radio during a FRESH. One radio: the scan takes it off the AP's channel (and a joined hotspot's) for each channel it
scans, and nothing here sets how long it stays (wpa_supplicant's SCAN takes no dwell time; the driver's is its own, not
measured). So a phone's CarPlay on the adapter's AP stalls, picture and audio, for up to the scan's seconds (whether a
phone ever drops its session over it is not known), and a Wi-Fi link riding this radio (mode `ap`'s AP, or the hotspot
the station is joined to) closes if 6 s pass with nothing received (3 s before 1 Dec 2026): Carlink connects again and
asks LAST. Hence the rules above: no FRESH in a CarPlay start (a FORCE goes ahead), never two at once, and a scan under
10 s old reused.

The 2.4 GHz energy detect (ADDENDUM 29): with a link set up, the scan's own supplicant starts after `ocbmd edmac`, as the
keeper's does; an adapter with no link keeps the firmware's default (docs/wireless/01_BT_AND_RADIO.md, "REGULATORY":
adapters with no link keep it). Scans at 2.4 GHz worked with it on: on the 25 Nov benches the station's directed scans
found the hidden hotspot on channel 6, and what failed was its unicast exchange.

Privacy: the names go to the host in this reply and nowhere else: no log line names one, no file holds one; the last
list stays in ocbmd's RAM. The box log says counts and times: `[wifi_sta] [up N] host scan of every channel: ok in 4 s`
(the hotspot mode), `[radio_hal] [up N] wifi_scan: every channel on sta0, its own supplicant: done in 4210 ms, then as it
was` (no hotspot), `ocbmd wpa: list: 23 networks heard` (each list), one line for each decision: `wifi_scan: the AP
serves wlan0, not the station's sta0: the scan runs beside it (CarPlay pauses for it, nothing restarts)`, `wifi_scan: no
hotspot stored and the station still up (its keeper stopping): its DHCP client and supplicant stopped first, in N ms`,
`host scan: forced in a CarPlay start: not held (that start may stall for the scan, or restart with it)`, `host scan of
every channel (forced): ok in 4 s`, and the refusals (`host scan: busy, CarPlay starting`, `host scan: busy, CarPlay
starting (the station paused)`, `host scan: busy, hostapd starting (the AP layer holds the station still)`, `host scan:
busy, the station keeper's supplicant not up (the keeper starting, or stopping)`, `host scan: busy, no station keeper
running (ocbmd starts one)`, `host scan: busy, the wlan lock held`, `host scan: busy, the CarPlay AP holds the station's
interface sta0 (raised before the hotspot was set up): a forced scan restarts CarPlay`, `host scan: none, no supplicant
on this adapter for a station`, `wifi_scan: busy, the wlan lock held`, `wifi_scan: busy, the set-up network holds the
station's interface (ocbmd ends it at a USB host's first frame)`, `wifi_scan: busy, the CarPlay AP holds the station's
interface (no link): a forced scan restarts CarPlay`, with `the link key alone, no hotspot`, `raised before the hotspot
was set up` or `raised before mode ap was set up` in its place, `wifi_scan: busy, a call (the microphone stream open):
CarPlay not restarted`; until 1 Dec 2026 also `wifi_scan: busy, an AP holds the station's interface`, the field log's
line for good); a FORCE's restart: `wifi_scan: forced, the CarPlay AP holds the station's interface (no link): its
session restarts around the scan`, `[sup] wireless restart for a forced Wi-Fi scan: the session ends, and starts again
once the scan is over`, then `[radio_hal] [up N] wifi_scan: forced: the session ended in 1420 ms, the AP down for 5230
ms, CarPlay restarting` (from the restart asked to the session's daemons gone; from the AP's teardown to the scan's end,
the lock let go: the session's start raises it again).

Example (the test vector in ocbmd's `scan.rs`): LAST answered with two networks, the list 3 s old: `Example Net` on
channel 6 at -40 dBm, WPA2-PSK, the hotspot the link holds; and the 4 bytes `43 61 66 e9` (not UTF-8) on 36 at -71 dBm,
open. Then a FRESH just started with nothing known yet. Then, with no link and the CarPlay AP up, LAST after that FRESH
with nothing heard before (`5`, no list), and the FORCE Carlink then sends (the request, `[0x0F][0x02]`).

```
82 0f 00 03 00 02
0b 45 78 61 6d 70 6c 65 20 4e 65 74 85 09 d8 01 03
04 43 61 66 e9 3c 14 b9 00 04

82 0f 04 ff ff 00

82 0f 05 ff ff 00
0f 02
```

## Route A: the phone's video inside CarPlay (OCBM 2.0, 12 Nov 2026)

iOS 26 and later let a CarPlay head unit show the phone's AirPlay video. The box offers it in every
session and only carries the traffic; the play queue, the player and the parked rule are the host's.
Always on since 2.0: the AirPlay video probe's switch file, `/etc/ocbm/airplay_probe`, is gone, and a
copy left on an adapter is ignored. Source: `crates/vendor/receiver/src/{probe,playback,tunnel}.rs`.

- **The offer.** `/info` carries `videoPlaybackInfo` (`videoPlaybackAllowed` true, `featuresEx` = the
  `features` bits as bytes, low byte first, trailing zeros dropped, Base64) and `playbackCapabilities`
  (no FairPlay secure stop, no UI for audio-only content). The phase-1 SETUP echoes `videoPlayback`
  when the phone proposes it, and only then.
- **Whether video may play** is the host's word: `[INPUT_COMMAND][CMD_VIDEO_ALLOWED 0x13][allowed
  0|1][VIDEO_STATUS_*]`, status `IDLE 0` / `VIDEO 1` / `AUDIO_ONLY 2` (a missing byte is idle).
  carplayd sends it to the phone as `setVideoPlaybackAllowed{videoPlaybackAllowed, playbackStatus}` in a
  session that negotiated `videoPlayback`: at RECORD, then on each change. Before RECORD the word is
  kept; until the host has said, nothing goes out. Carlink allows it only while the car is known to be
  parked.
- **The play queue** rides the phone's shared DataStream (the Playback client,
  `A6B27562-B43A-4F2D-B75F-82391E250194`). Phone to host: each message reaches CH_METADATA as a
  `META_JSON` record `{"kind":"dataStream","stream":N,"client":"<clientTypeUUID>","message":{...}}`,
  the message's plist as JSON. Host to phone: `[INPUT_DATASTREAM 0x0A][stream u32 LE][JSON]`, up to
  `MAX_INPUT_DATASTREAM` (16 KiB), turned back into a binary plist on the event channel.
- **The phone's network.** The phone's `setProxyParameters` reaches the host as every `/command` does
  (`META_CMD`). The host runs TLS 1.3 with the phone's pre-shared key and the proxy's CONNECT, and the
  box carries the bytes: host to box `[INPUT_TUNNEL 0x0B][op][id u8][data]` (data up to
  `MAX_INPUT_TUNNEL`, 16 KiB), box to host on CH_TUNNEL `0x0025` (seam `:9006`, `[u32 BE
  "TUNL"][u32 BE len][op][id][data]`, len = 2 + data). Ops: `TUNNEL_OPEN 0x01` (host to box, data
  `[port u16 BE][the proxyUrl's host, UTF-8]`), `TUNNEL_DATA 0x02` (both ways), `TUNNEL_CLOSE 0x03`
  (host to box: close it; box to host: it closed, data the reason, maybe empty), `TUNNEL_OPENED 0x04`
  (box to host). A tunnel connects only to the session's phone, by its own address or a link-local
  IPv6 one on its link, never elsewhere on the box's network.
- `INPUT_DATASTREAM` and `INPUT_TUNNEL` are the only `INPUT_*` sub-frames allowed past carplayd's
  64 B.
- **Retired in 2.0, never to be reused:** `CMD_VIDEO_SCREEN 0x14`, the probe's screen borrow
  (`changeModes` borrowID `VideoPlayback`), which iOS answered `400` nine times of nine and which
  video plays without. The probe's other words (route C's second `_airplay._tcp` receiver, `bits`,
  `noallow`) were never protocol and are gone too.

## Self-describing streams (how features stay data, not protocol)

**There is no `STREAM_OPEN`/`STREAM_CLOSE`, on CTRL or anywhere else.** An earlier draft of this
document sketched a `STREAM_OPEN { streamId, streamType, codec, params (TLV) }` on CH_CTRL. It was
never implemented: no such opcode exists in `crates/ocbm-proto/src/lib.rs` (the `CT_*` space,
`0x01`-`0x1B`, is handshake, session lifecycle, box->host status and the log-stream arm only), and nothing in the
workspace emits or parses one. The sketch is recorded here as history so it is not re-derived;
**do not implement against it.**

The *goal* it expressed - the envelope never learns about features; a stream's role, codec and
parameters travel as data - is met today by four real mechanisms:

1. **Channel id = stream role**, fixed at design time rather than assigned at runtime.
   `CH_VIDEO 0x0020` main screen, `CH_ALT_VIDEO 0x0024` cluster, `CH_MEDIA_AUDIO 0x0021`,
   `CH_ALT_AUDIO 0x0022` voice sink. The box binds AirPlay stream types to lanes statically
   (`receiver::session`: type 110 -> seam `:9001`, type 111 -> `:9005`; audio routes by
   `audioType == "media"` -> `:9002`, else `:9003`), and ocbmd maps seam port -> channel from a fixed
   table. A lane's identity is structural, so a receiver needs no stream registry.

2. **Audio: `SEAM_FORMAT` is the per-stream descriptor** - `[0x02][scid u64 LE][codec u8]
   [rate u32 LE][ch u8][bits u8][audio_type u8]`, on the media lane itself (see §Media transport for
   the byte-exact framing). Codec `0 PCM / 1 AAC-LC / 2 AAC-ELD / 3 OPUS` (4 retired); `audio_type`
   `0 media / 1 telephony / 2 speechRecognition / 3 alert / 4 default / 5 compatibility`. Every
   `SEAM_KEY`/`SEAM_PKT` is scid-tagged too, so **N concurrent audio streams share one channel** and
   a host keeps per-scid key/format/decoder tables. New codecs are new enum values; an unknown value
   is logged and its AUs dropped, never fatal. This *is* the "audio descriptor" the sketch wanted,
   just on the data lane rather than CTRL.

3. **Video: the codec is in-band and implicit.** There is no codec field on any OCBM video message.
   Screen-header **opcode 1 = VideoConfig** carries a plaintext `avcC` (H.264) or an ISO
   `hvc1`/`hev1` VisualSampleEntry wrapping `hvcC` (HEVC); under `OCBM_FWD_ENC` the box forwards it
   untouched and **the host sniffs which it is** and (re)configures its decoder. Switching codec
   mid-session therefore needs no protocol change - but equally, nothing on the wire ever *names*
   the codec.

4. **Per-stream negotiation is the phone's own SETUP**, answered box-side from the pushed config.
   Its `streams[]` array of `{type, streamConnectionID, audioFormat, input, dataPort}` is already a
   self-describing, per-stream open/close in Apple's own vocabulary; OCBM does not re-encode it.
   (OCBM 1.0.4 and earlier could relay it to the host on `CH_RTSP`, now retired.)

**What is genuinely not supported (open item).** Video lanes are **fixed and capped at two** - one
main, one alt/cluster. The box dispatches only AirPlay stream types 110 and 111, each to its own
seam, queue and channel; `videoStreamsConfig.altVideoStreams[]` is parsed as an array but only its
first entry is ever used, and `/info` advertises at most two `displays[]`. The video seam's key
message does carry an `scid`, but the host discards it and keys nothing by it. A third video stream,
or two multiplexed on one video channel, would need new channel ids (or adopting the audio lanes'
scid tagging on the video lanes) - **not** a new CTRL message. Audio has no such limit.

Consequently:

- **HEVC** is not a codec enum on OCBM. It is `accessoryConfig.enablesHEVC` in the pushed YAML ->
  the receiver's HEVC lever -> `hevcInfo = {}` in `/info` + `"hevc"` in the SETUP-response
  `enabledFeatures`, after which iOS's choice arrives as the opcode-1 config record the host sniffs.
- **Alt/cluster screen (type-111)** is not "a second VIDEO stream with `streamType=altScreen`". It is
  a second `displays[]` entry (own uuid/dims/viewAreas + `altScreenURLs`) gated on the YAML's
  `altVideoStreams[]`, echoed as `"altScreen"` in `enabledFeatures`, carried on its own channel
  `CH_ALT_VIDEO`, and forward-gated default-OFF box-side until the host sends
  `CMD_NAV_START/CARD/APP`. It is addressed by that display's **uuid**, never by a stream id.
- **`viewAreas`/`safeArea` are not stream params.** They are `/info` `displays[].viewAreas`
  structures built from the pushed YAML and negotiated with iOS (honoured only when `"viewAreas"` is
  echoed in `enabledFeatures`) *before any stream exists*. They could not ride a host<->box stream
  open even in principle.
- **Wireless / buffered audio** is a `SEAM_FORMAT` codec byte plus the YAML `audio` block, which
  chooses which formats `/info` advertises.
  > **Format lists in this document are OCBM extensibility illustrations, NOT CarPlay capability
  > claims.** **CarPlay negotiates none of DDP, QAAC or Atmos** - `kAirPlayAudioFormat_*` tops out at
  > stereo AAC-LC 48 kHz, with no channel count above 2 and no object-based entry in any SDK
  > revision. See [`../carplay/06_AV_PIPELINE.md`](../carplay/06_AV_PIPELINE.md).

## Extensibility rules (the "no rewrite, ever" contract)

1. **Frozen envelope.** The 16-byte header never changes; `length` makes unknown content skippable.
2. **Broad channels**, never codec-specific — honoured for the transport-shaped lanes, but
   `CH_ALT_VIDEO` / `CH_ALT_AUDIO` / `CH_MIC` are **role**-specific by deliberate decision, because a
   shared lane would have forced host-side demux and a second decoder off one buffer.
3. **Capability negotiation** mirroring CarPlay's `features:[]` + `audioFormats` bitmask; operate on
   the intersection; graceful fallback.
4. **Self-describing streams — as data on the stream's own lane, not as a CTRL stream-open.** Audio
   carries a per-stream `SEAM_FORMAT` descriptor inline on the media channel, and every audio message
   is scid-tagged so one channel carries N concurrent streams. Video carries its codec in-band as the
   plaintext opcode-1 avcC/hvcC config the host sniffs. Per-stream *negotiation* is the phone's own
   SETUP, answered on the box. A stream's *role* is its channel
   id, fixed at design time — which is why video is capped at `CH_VIDEO`/`CH_ALT_VIDEO` and a third
   video stream would need a new channel id, not a new message. **There is no `STREAM_OPEN`.**
5. **TLV / keyed metadata + control**; hard rule: **skip unknown TLVs/keys/streamTypes/codecs**,
   never fatal.
6. **Reserved + experimental ranges** — add channels/enums without collision or a version bump.
7. **Retired numbers stay retired.** A channel, opcode, capability bit or marker that leaves the
   protocol is listed in `ocbm-proto`'s retired table and never assigned again (§"Retired numbers").

The only thing that could force a real rewrite is changing the envelope itself — which
capability-versioning lets you avoid even then.

## Retired numbers (OCBM 1.0.5, 8 Nov 2026)

A box on 1.0.5 or later advertises `caps = 0x000007d1` in `HELLO_ACK`: `CAP_CONSOLE 0x01`,
`CAP_FILE 0x10`, `CAP_PHONE_POLICY 0x40`, `CAP_PAIR_WINDOW 0x80`, `CAP_INSTALL 0x100`, `CAP_UPDATE 0x200`
and `CAP_PHONE_SWITCH 0x400`; the `wifi-link` branch adds `CAP_WIFI_LINK 0x800` (`0x00000fd1`) and, from 30 Nov 2026,
`CAP_WIFI_SCAN 0x1000` (`0x00001fd1`). Earlier boxes advertised `0x000007ff`. Every number below left the
protocol in 1.0.5 and is **reserved: never reuse one**. A host that still meets one (an older box) may
handle it as before or ignore it; a box on 1.0.5 never sends one and ignores one it receives.

| Kind | Number | What it was |
|---|---|---|
| channel | `CH_MFI 0x0001` | the host MFi relay (the chip's only users are now the box's own daemons) |
| channel | `CH_IP 0x0010`, ops `IP_OPEN 0x01` / `IP_DATA 0x02` / `IP_CLOSE 0x03` / `IP_OPEN_UDP 0x04` | the userspace TCP/UDP relay (Android Auto's transport) |
| channel | `CH_ETH 0x0012` | the raw `ncm0` Ethernet bridge |
| channel | `CH_RTSP 0x0041`, ops `RS_OPEN 0x01` … `RS_ERR 0x05` | the app-driven SETUP relay (seam `:9106`) |
| channel | `CH_ECHO 0x00FF`, `CH_DISCARD 0x0FFF` | the throughput benches |
| control | `CT_SRC 0x04`, `CT_ETH_START 0x06`, `CT_ETH_STOP 0x07` | the downlink flood and the Ethernet bridge |
| capability | `CAP_ECHO 0x02`, `CAP_MFI 0x04`, `CAP_IP 0x08`, `CAP_ETH 0x20` | the four above |
| projection mode | `PM_WIRED_AA 0x03`, `PM_WIRELESS_AA 0x04` | the Android Auto owners |
| log source | `4` (`aa-bridge`) | the Android Auto bridge's log |
| audio seam | marker `0x03` (`SEAM_PKT_PLAIN`), `SEAM_FORMAT` codec `4` (mSBC), `CT_UPLINK` codec `4` | btd's Bluetooth call audio |

The specification of each is at tag
[`v1.0.4`](https://github.com/enigy/ocbm/blob/v1.0.4/docs/carplay/01_OCBM_PROTOCOL.md).
