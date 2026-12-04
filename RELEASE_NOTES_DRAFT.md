# The Wi-Fi link: release notes draft (1 Dec 2026: OCBM 3.0.0 and Carlink 4.00, not merged)

OCBM 3.0.0 and Carlink 4.00 (v400, versionCode 400). Nothing here is released yet. A major release: the owner's decision
of 1 Dec 2026. The notes for 2.6.0 and 3.20, released 15 Nov, are this file at 8e43aea; 2.6.1 to 2.7.1 and 3.21 to 3.31
have their release texts in `releases/` only.

## What shipped

- **OCBM 3.0.0: `wifi-link`** (a merge-commit PR to main, "OCBM 3.0.0: ..."; the release files are the Mac's build from
  3ec9858, main's merge commit). The changes are ff18b22 to 8a8c92d, 113 commits on 2.7.1 (main 440a0ad; v2.7.1 is
  7012dcf), then the two-step text named 3.0.0 (4ab1c30), the macOS CI's list (d1a18c2) and the version (30aa391,
  ccpa/installer/VERSION and MIGRATING.md's label), then the supplicant's notice (62b18a2:
  ccpa/wpa_supplicant/wpa_supplicant.NOTICE, wpa_supplicant's BSD terms and libnl's LGPL-2.1, the image's
  NOTICE.wpa_supplicant beside the payload, not placed) and the 2.4 GHz decision recorded (45c6284: the docs, the README
  and ocbmd's edmac.rs comment, its lines kept) and the set-up network's limit on the IW416 in the protocol doc
  (74b4621), then the owner's licence decisions of 2 Dec: the supplicant's compiler pinned (9b41527: zig 0.17.0 in
  tools/build_wpa_supplicant.sh, which refuses another; a build at the pin byte-identical to the benched supplicant),
  musl's notice (70c5f75: ccpa/musl/musl.NOTICE, musl's COPYRIGHT as zig 0.17.0 carries it, the image's NOTICE.musl
  beside the payload, not placed) and two doc corrections (fe7f443: the hidden hotspot found by its name, README's
  "(hotspot)"), then the Rust programs' notice (86dedc0, f3f387e, bee9056: ccpa/rust/rust.NOTICE, written by
  tools/rust_notice.py and checked against Cargo.lock, the image's NOTICE.rust beside the payload, not placed), then the
  first release review's fixes of 2 Dec (c4026e3, cd5bf6a, c2788ae, docs 9aa6504): the set-up network off (every start
  writes /etc/ocbm/wifi_setup_off, radio_hal.sh's setup_ap_on refuses without a bench switch, OCBM_WIFI_RESET removes
  the link alone), OCBM_WIFI_RESET's rename first (a stick that cannot be written no longer repeats it every 2 s), both
  packers refusing a payload without ocbm-wpa_supplicant unless OCBM_BENCH_WITHOUT_SUPPLICANT=1, and docs, then the
  installer's prune counted at 0.8 (ada0a33, Before merging), then the answer to the truck's misses of 2 Dec (28b4ac5
  to d25cbf6, below), a test's stand-in (3c10b7a) and docs (9c4794e: the first set-up over USB direct or the bridge;
  without the bridge, no USB to fall back to), then the shell suites' timing made to hold on a loaded host (efe6330,
  87fcb64, c725437, 0cb9268, 01ae10a, d8d17ad, 86ef9d0: tests only; CI's Rust and Shell suites green on 86ef9d0), then
  the second release review's fixes of 3 Dec (37d6d38, 0f006c3, 6a04308, dd7765c, c82d96a, docs 7c0a4f6: the branch
  review-fixes-3.0.0, merged as 7c21bcf; below). The benched build is 8a8c92d (bench_wifi24); the first review's fixes
  change four payload scripts (ocbm_dispatch.sh and radio_hal.sh; ocbm_revert.sh and stock_restore_box.sh in comments
  only), 28b4ac5 to 6372e61 change btd, ocbmd and three payload scripts (radio_ap_up.sh, radio_hal.sh, wifi_sta.sh), and
  the second review's fixes change btd, ocbmd and wifi_sta.sh again, so the release build needs a bench of its own
  (Before merging). The release's programs are 7c21bcf's (the Mac's bench_wifi27, "3.0.0 ocbm 7c21bcf"), whose bench on
  the dev adapter is owed (Before merging): no hardware has run them yet. They differ from the vehicle-tested
  bench_wifi26's ("3.0.0 ocbm d25cbf6") in btd, ocbmd and wifi_sta.sh only (the second review's fixes). The owner ran
  bench_wifi26 in the vehicle on 2 Dec with Carlink 3.36 and the phone off Wi-Fi, where the AP's name per channel
  worked, and on 3 Dec with Carlink 3.37 (Carlink, below); the phone joined each time, and no fallback fired. The owner
  chose to skip bench_wifi26's desk bench (Not in this release). Commits after 7c21bcf, if any, may change only tests
  and docs (Before merging). Opt-in: with no Wi-Fi link set up nothing of the link runs (its AP on `sta0`, as in 2.7.1),
  but for the exceptions under Upgrade notes.
  - the link (ff18b22, 968778c, 442234f, 08fc814, 0f14b3e, bcf0233, 9427e12, 269f1f7, 0ab8448): OCBW v1 on TCP 7020
    (`crates/ocbm-link`: HMAC-SHA256 proofs, HKDF-SHA256, ChaCha20-Poly1305 records), `_ocbm._tcp` over mDNS, one host
    at a time over USB or Wi-Fi, a USB frame first; the dead-link rule 6 s, as Carlink's (0ab8448, was 3 s);
  - the hotspot mode, MGMT_WIFI_LINK v1 (061e30c, 7c5444e, d00a141 to d20fe96, 424aeff to 80ac80f, 451eecb to b723f8e,
    6c38f0f to 386fd55, retired 27 Nov in b9a7482 and restored 28 Nov in d055eee, a09e9e0, a3efd8d, 4c7d571, 7508067,
    8a04288): the station keeper `wifi_sta.sh` and its DHCP hook, `ocbm-wpa_supplicant` (wpa_supplicant 2.11 with
    libnl 3.12.0, static, WPA2-PSK only, `tools/build_wpa_supplicant.sh`), `ocbmd wpa` in place of wpa_cli, the AP on
    the station's channel (never a radar channel, 20 MHz at 2.4 GHz), the hidden hotspot found by its kept address, one
    keeper across a restart;
  - mode ap, MGMT_WIFI_LINK v2 (8b26e62, 3e4ebe2, 477b374, b980458): the head unit on the adapter's own AP, up from
    power-up, on 2.4 GHz (channel 6) or 5 GHz, a band change on trial for 180 s;
  - M2, the adapter's own CarPlay session at power-up with a link set up (f1b5a88, e425a07, ada0a18, e5fe56b, 6c85edb):
    a host attaches at SUBSCRIBE, the phone's metadata replayed, 180 s for a first host and 60 s after the last;
  - M3, the set-up network with no USB, OCBS v1 and its 4-digit code (674f6fa, 6d2b32a, a8cd03a, 5b4bf25, 769be05):
    built, not benched, and shipped OFF (the first release review's R1, c4026e3; Not in this release, below);
  - the IW416's 2.4 GHz energy detect off with a link set up (4ec3555, `ocbmd edmac`, ADDENDUM 29);
  - MGMT_WIFI_SCAN, the networks the adapter's station hears (5837d86, c55b93d, 95f9190): LAST, FRESH and FORCE, and
    BUSY_AP, where a forced scan restarts CarPlay, never during a call;
  - a serializing USB driver (efd851f, 664072b, d141d77, 5ed6b6e): a USB host's HELLO restarts ocbmd for one USB-only
    start, which goes back to Wi-Fi hosts once its host has stopped and USB is quiet;
  - the AP's safety net (8d8adf0, 1c8b08f, 1a0646b): hostapd known by its own name, each bring-up's outcome in the box
    log, and wifi_ap_rescue once a handoff (the 29 Nov vehicle boot with no AP);
  - the truck's misses of 2 Dec answered (a phone on no Wi-Fi network went to the channel where it last used the AP's
    name, not the one the 0x5703 named; 28b4ac5, ba80cc8, 37d8071, 6372e61, docs d25cbf6;
    docs/wireless/01_BT_AND_RADIO.md): the hotspot mode's AP on a channel other than its own named for it
    (`CarLink-xxxx-Ch6`, the same passphrase; the plain name with no link, on the AP's own channel, in mode ap and
    after a fallback), no 0x5703 before the AP is enabled on the channel it names (btd asks wifi_ap_rescue itself, at
    most once in 15 s), and the fallback: no join 35 s after a 0x5703 that named the link's channel gives the hotspot
    link up (/tmp/wifi_link_fallback: the station stopped, the AP as with no link, the phone paged at once, no station
    keeper) until a host's CT_STOP, a new MGMT_WIFI_LINK, a reboot or, since the second review, its lapse (below);
    `link_join_secs` (10 to 300, or off) for the bench;
  - the second release review of 3 Dec (two reviewers and two skeptics, on the delta since the first review), its five
    findings fixed on review-fixes-3.0.0 and merged as 7c21bcf (the suites only; bench_wifi27's bench owed, Before
    merging). F1, which would have blocked the release (37d6d38, btd's wifi_handoff.rs): 28b4ac5's ordering rule
    withheld the 0x5703 for as long as hostapd's AP-ENABLED was not in /tmp/box.log, so on a unit whose hostapd writes
    no such line there (its own build, or the line lost), on any driver and with no link too, the phone's 0x5702s went
    unanswered until btd's 90 s rule ended the session, every session; now, at the bound (5 s, 10 s after a rescue),
    btd replies anyway when the AP layer's own result says up on that channel, its hostapd lives and no bring-up holds
    the wlan lock, and says so (`... replying without AP-ENABLED`); any hostapd line with the word counts, the bare form
    too, the AP layer's own lines never. F2, a blocker (0f006c3: ocbmd, with btd and box-common): after a fallback a
    Carlink without the bridge, which reaches the adapter only over the hotspot link the fallback cut, could send
    neither a CT_STOP nor a set-up, so the head unit had no CarPlay until the adapter restarted; now ocbmd's keeper
    watch lets the fallback lapse 60 s from the flag's time (wifi::LAPSE, from the flag's mtime) when no host attached
    meanwhile: it writes /tmp/wifi_link_fallback_lapsed, removes the flag and starts the station keeper, as a CT_STOP
    does. A host holds the fallback: a CT_SUBSCRIBE while the flag stands, over any transport, or a host subscribed
    over USB at a look; the Wi-Fi host from before the flag (its link cut) and M2's session with no host hold nothing.
    After a lapse btd arms no watch again that boot (link_fallback.rs, link_channel); a new link set-up removes the
    marker, a host's CT_STOP leaves it, a reboot forgets it. F3 (6a04308, btd): a watch from an earlier 0x5703 that
    named the link's channel outlived a later 0x5703 that handed the phone another AP (its own channel, mode ap,
    another channel, the link removed), so its time could end in a fallback for an AP the phone was not sent to; now
    that 0x5703 drops it, in one line. F4 (c82d96a, wifi_sta.sh): the keeper's cleanup could flush the station
    interface's address while the fallback's AP start, on that same interface (sta0), held the wlan lock, failing that
    start until btd's rescue at the next 0x5702; now it leaves the address alone while a live pid holds the lock (the
    DHCP client's own release clears the station's). F5 (dd7765c, btd): a fallback flag that could not be written was
    ignored and the fallback went on without it; now that is said in both logs, the session is left alone under its
    own 90 s rule, and btd arms no watch again in that run. Docs: 7c0a4f6. Choices, recorded, not defects: a host that
    attaches within the 60 s holds the fallback for good (until a CT_STOP, a new set-up or a reboot); an ocbmd that
    starts while the flag stands begins held (no lapse: it saw only part of the window); the join watch keeps its first
    0x5703's time across the phone's re-pages. Read from the code for the release texts: the lapse moves no AP. After a
    real fallback the AP runs on the first interface (sta0 on the IW416), the station's own, and the keeper waits for
    it to go (wifi_sta.sh, "the station waits for it to go"), which is at the end of the session then running (the
    supervisor's teardown, radio_hal.sh wifi_ap_off): M2's session ends 60 s after its host left (SELF_HOLD) or 180 s
    after it began with none (SELF_FIRST_WAIT), and a host's own session ended already, when its heartbeat stopped. So
    the station joins the hotspot again 60 s after the flag or at that session's end, whichever is later; v3.0.0.md
    says so;
  - going back to stock and the self-test (061e30c, 609f351, 184bdb4, daf3427): the link's files go with OCBM, its key
    and the hotspot's first; `ocbmd wpa` is no daemon to the self-test;
  - updates (ad0be08, e015917, 5f51a85): final_kb 3950, the release package from 2.7.1 alone, two steps for older
    adapters, and its guards.
  Protocol additions, nothing retired: MGMT_WIFI_LINK 0x0E, MGMT_WIFI_SCAN 0x0F, CAP_WIFI_LINK 0x800, CAP_WIFI_SCAN
  0x1000, MGMT_INFO's `wifi_link`.
- **Carlink 4.00 (v400): `wifi-link`, 123 commits on 3.31 (8f5bdd8) at 409fa44, merged to main as ce7c253 (dbc5290 on 1 Dec,
  then the README's and SECURITY's Wi-Fi link texts, the set-up row hidden (1c1a838) and the first release review's
  fixes, then Carlink's own restart on the link (127b8c6 to 869fd8b), the USB direct wording of 3 Dec (0dee2fa to
  a4f6b94) and the README's corrections from the second release review (409fa44, the branch's head now); 7fb2d72,
  6d53e9a and aa0deea are its [335] to [337], the Wi-Fi link test builds 3.35 to 3.37), plus the [400] commit, 18af8d9**
  (version 4.00; the v2.7.1, v3.0.0 and installer-3.0.0 pins). It is v331 plus:
  - Adapter connection: Wi-Fi, USB direct (609a149) or USB bridge; the Wi-Fi link's two modes, Hotspot and Adapter's
    Wi-Fi (e05f1d7, eb843ce, 504afba to ae61e85, f0ae407, 948a429, 4b44415, 2574802); the set-up with no USB (3d489f7,
    5caa6bd, f129518) is built but hidden in 4.00 (1c1a838, `SETUP_NETWORK_OFFERED = false`): OCBM 3.0.0 offers no
    set-up network, and the first set-up needs USB;
  - the hotspot picker from the adapter's own scan, Refresh scanning anyway (63b9778, 32571a7, c8180dc, 386bb22,
    c86b9b9, 4344546, 8e3dc16, 3bd257f, 8c6925b);
  - the set-up kept across a switch to USB (0590648), the road and status lines (d1b7206, 8aedb65, a533e92, ecd925b,
    3ed1f66), Wi-Fi first, then USB (b5f3dd8, e8b12f4, 23355e6, 5ecda91), the dead-link rule 6 s (0169e95);
  - Carlink's own restart on the link (127b8c6, 6e6b159, 4b72a96, bdc5d53, 869fd8b): after a set-up of the driver's that
    the adapter took over USB, Reset connection once by itself (LinkRestart: not during a call, not unless parked, not
    while a reset runs; off the link's network it waits up to 10 minutes, looking every 2 s), and Reset connection
    claimed as it is asked. In the vehicle on 3 Dec with 3.37 and OCBM d25cbf6 (bench_wifi26), passed: the set-up was
    accepted, the restart started within a fraction of a second, the phone joined `-Ch6` 1.4 s after it was named (the
    hand-off's 0x5703), and the picture came over Wi-Fi about 31 s after the set-up was sent; no fallback;
  - USB direct for the first set-up without the bridge (0dee2fa, f6abf36, 1be8b1f, 56ea09f, a4f6b94): Settings and the
    connecting screen say to allow USB access when Android asks, and the bridge panel calls the bridge optional (turn
    icons, converting a stock adapter); words, comments and docs only. In the vehicle on 3 Dec with 3.37 on USB direct,
    passed: Android asked once, and the Wi-Fi link was set up over it and used;
  - audio catch-up after a link stall (c972741, 3cc9b1f);
  - two-step adapter updates (faa88a0, f374072, dc62a4c);
  - Settings: Adapter Config, Bridge Config and About (d0e6a02, 6ed95cd, a66f91c);
  - the README's Wi-Fi link sections, with the owner's step for an iPhone that won't join after a switch to Hotspot
    (79a03f1, 9aa8ff8), its first set-up needing USB (d389565), and SECURITY's Wi-Fi link (d6120ad); then 409fa44
    (the second release review, 3 Dec; README only): where the restart's line shows, its parked gate, a network name
    Carlink can't read (with no location access the join wait ends on any Wi-Fi network), and one more known limit, a
    wrong hotspot name or password without the bridge (Remove the Wi-Fi link, then set it up again).

## Not in this release

- The Wi-Fi link's unbenched parts (docs/ops/04_OPEN_ITEMS.md, its item): mode ap's CarPlay and head unit together on
  one 2.4 GHz channel over long drives, the band trial's 180 s, a serializing driver's fresh read on the vehicle's
  module, the 6 s rule against a head unit's own scan, M2's phone audio with no host attached.
- The hotspot mode's fallback (37d8071, 6372e61) and its lapse (0f006c3) have never run on hardware: the owner chose to
  skip the desk bench of d25cbf6, in the vehicle tests the phone joined, and bench_wifi27's bench is owed (Before
  merging; docs/ops/04_OPEN_ITEMS.md, its item (11), has what a bench owes). v3.0.0.md describes both, with two known
  limits: without the bridge, Carlink cannot reach the adapter after a fallback until the adapter goes back to the
  hotspot by itself (60 s after the flag, or at the end of the CarPlay session then running, whichever is later; once
  per start) or USB direct (read from Carlink's code and the firmware's), and Carlink 4.00's Settings meanwhile says
  "The adapter is looking for the hotspot." (MGMT_INFO's `"state":"joining"`), a wording gap in 4.00.
- Carlink's own restart on the link beyond the 3 Dec test: its wait for the head unit to join the link's network, its
  call and parked gates, and the Adapter's Wi-Fi paths have not run in a vehicle. The Settings and connecting-screen
  wording of 3 Dec (0dee2fa, f6abf36) ran in unit tests only.
- Mode ap's 2.4 GHz AP named for its channel (`-Ch6`): a proposal, not built; the owner's decision of 2 Dec keeps the
  plain name in mode ap on both bands (docs/ops/04_OPEN_ITEMS.md). v3.0.0.md states the 2.4 GHz case as a known limit.
- M3, the set-up network with no USB: OFF in 3.0.0 (the first release review's R1, c4026e3; the owner's decision of
  2 Dec that the first Wi-Fi set-up needs USB). It was on by default on a never-used adapter and an open door:
  first-come trust over an exchange nothing authenticates, so anyone in radio range could store a link key of their own
  and then hold the box (console, file pushes, updates). On IW416 adapters it was silent only by accident (it runs on
  2.4 GHz channel 6 with no link set up, so without the energy-detect fix, and the 28 Nov bench saw no beacon at 2.4 GHz
  without it); an RTL8822CS adapter, which the installer accepts, would have put it on the air. Now every OCBM start
  writes /etc/ocbm/wifi_setup_off, radio_hal.sh's setup_ap_on refuses without a bench switch, OCBM_WIFI_RESET removes
  the link alone, and Carlink 4.00 hides its set-up row (1c1a838); its README says the first set-up needs USB
  (d389565). Before it comes back: an authenticated exchange, the 2.4 GHz fix with no link, a bench
  (docs/ops/04_OPEN_ITEMS.md).
- An update pushed over the Wi-Fi link is kept or put back only once the adapter has heard a host after its restart:
  a version whose Wi-Fi side never comes up waits in its trial until a USB session reaches it, and that session keeps
  it (the self-test and the answer watch look at USB-era signals only; docs/ops/04_OPEN_ITEMS.md). The fix can ship
  with the next package; 3.0.0's own update comes from 2.7.1 over USB and is unaffected. Said in v3.0.0.md.
- carplayd's receiver kept to the adapter's own Wi-Fi in the Hotspot mode (the first release review; the owner's
  decision of 2 Dec 2026: a known limit of 3.0.0, addressed in a later version). It listens on :5000 and sends its mDNS
  advert on every interface, so every device on the hotspot reaches it; closing it is a carplayd change (carplayd would
  join the package, and a new bench). Both release texts state it under Known limits, in the wording proposed to the
  owner; docs/ops/04_OPEN_ITEMS.md keeps it open for a later version.
- The no-link AP on `wlan0`, so that a scan never restarts CarPlay: not built, the owner's decision
  (docs/wireless/01_BT_AND_RADIO.md, "The station's scan for the host").
- WPA3-only hotspots: the supplicant has no SAE.
- A Linux CI job for the BusyBox suites under BusyBox 1.32.1 (docs/ops/04_OPEN_ITEMS.md); the supervisor's suite is not
  in the macOS workflow either.
- Two licence points, kept as known gaps for 3.0.0 (the owner's decision, 2 Dec; docs/ops/04_OPEN_ITEMS.md, wifi-link
  70c5f75): libnl's copyright line among the ones `ocbm-wpa_supplicant` shows (`-v`), which the LGPL-2.1's section 6
  asks of a program that shows its own, and a notice file inside the update package (the notices travel in the
  installer image and the release notes). Not in the release texts.

## Release texts

For the Mac to publish once Scott OKs them:

- `releases/v3.0.0.md`: release v3.0.0, "OCBM 3.0.0", with five assets: ocbm-update-3.0.0.tgz,
  ocbm-update-3.0.0.tgz.sha256, wpa_supplicant-2.11.tar.gz, libnl-3.12.0.tar.gz and NOTICE.rust. New: the package
  carries `ocbm-wpa_supplicant` (BSD and LGPL-2.1, licences in the notes) and not carplayd, so the fdk-aac source is not
  attached to it.
- `releases/installer-3.0.0.md`: release installer-3.0.0, "OCBM 3.0.0 installer image", with six assets:
  A15W_Update.img, A15W_Update.img.sha256, fdk-aac-2.0.3.tar.gz, wpa_supplicant-2.11.tar.gz, libnl-3.12.0.tar.gz and
  NOTICE.rust.

Both bodies name their files ("Files on this release") before the licences. The two archives are attached as
`scratchpad/wpa/dl` holds them, byte for byte the ones the build used (the pins below); fdk-aac-2.0.3.tar.gz as for
2.5.0. Both name musl too (2 Dec: MIT, its COPYRIGHT in full, word for word as zig 0.17.0 carries it, which the image
holds as NOTICE.musl) for the programs zig links it into, with no source attached (it is in zig, lib/libc/musl), and
the zig the supplicant's rebuild needs, 0.17.0, pinned in `tools/build_wpa_supplicant.sh`. NOTICE.rust, on both
releases, is `ccpa/rust/rust.NOTICE` at 3ec9858, byte for byte the image's `tmp/ocbm/NOTICE.rust`: the crates, the
Rust standard library, LLVM's libunwind and zig's runtime in ocbmd, btd and carplayd, each entry's licence texts in full
(tools/rust_notice.py writes it, its test checks it against Cargo.lock). The update package carries no notice file, so
v3.0.0 attaches it, as it names the supplicant's licences in its body.
- `releases/carlink-v400.txt`: Carlink v400's annotated tag message (`git tag -a v400 -F releases/carlink-v400.txt`).
  Its subject is the release title and its body the notes; the workflow adds the commit list. The tagged commit's
  subject starts "[400]".

Their placeholders were filled from the Mac's release build of 4 Dec: the commit (3ec9858, main's merge of PR 14;
in each OCBM text) and the package's need (2,002 KB, twice in v3.0.0.md). This file's own were filled then too (Before
merging's sums, sizes and bench result), and Carlink's commits once [400] existed (18af8d9).
The two source archives are the ones `tools/build_wpa_supplicant.sh` pins (SHA-256 912ea06f... and
fc51ca71...).

The figures in them come from the docs: the step 1 needs (2,467 to 3,349 KB, docs/ops/00_BUILD_AND_DEPLOY.md), a final
adapter's 4.2 to 4.7 MB free, the forced scan's 15 to 20 s without CarPlay, M2's 180 s and 60 s, the band trial's 180 s,
the fallback's 35 s and the phone's 30 (OCBM's README; link_fallback.rs), its lapse's 60 s (ocbmd's wifi::LAPSE), the
90 s between calls once it has lapsed (btd's NO_CARPLAY_DEADLINE, control.rs) and the restart's 10 minutes (Carlink's
README; LinkRestart). That the station goes back at the later of the lapse and the end of the session then running is
read from the code (What shipped, the second review). installer-3.0.0.md's 3,280 KB is the image's BUDGET in the Mac's
bench_wifi27 build of 7c21bcf (3,664 KB with the spare, about 95 KB under the 3,760 KB the 28 Oct adapter had after its
prune); Before merging checks that the release build's is the same.
A dry build of the package at 30aa391 with the benched 8a8c92d programs (`--from` the published v2.7.1 package's sums):
"3.0.0 ocbm 30aa391", FROM_MIN 2.7.1, 14 files (13 plus retired.list), need_kb 1974, trial=no; its SHA256SUMS equal
the payload sums of the benched 8a8c92d image, file for file. The first release review's fixes change the sums of four
of those scripts (ocbm_dispatch.sh, radio_hal.sh, ocbm_revert.sh, stock_restore_box.sh), none of the programs'. A dry
build on 2 Dec at the fixes' head, with the same programs (all six byte-identical to bench_wifi24's): the package from
2.7.1 still 14 files, need_kb 1977 (was 1974), 1,134,218 B (was 1,132,239); the image's BUDGET 3,257 KB (was 3,255),
2,722,467 B; the bench package from every published version 3,927 KB (was 3,924), under final_kb 3,950. These dry
builds predate d25cbf6 and 7c21bcf, which change btd, ocbmd and three of those scripts (radio_ap_up.sh, radio_hal.sh,
wifi_sta.sh; 7c21bcf's fixes only wifi_sta.sh of them), so need_kb and BUDGET may have moved: the release build's own
figures go in Before merging. The Mac's bench_wifi27 build of 7c21bcf: the image's BUDGET 3,280 KB (was 3,257), and its
bench package from every published version stopped at about 3,952 KB, over final_kb 3,950
(docs/ops/00_BUILD_AND_DEPLOY.md: then drop the 1.0.x `--from`, not raise final_kb); the release package, `--from`
2.7.1 alone, is a build of its own.

## Upgrade notes

- **Updating from 2.7.1:** Carlink 4.00 offers it in the app (Settings › Adapter Config). An adapter still in its
  install trial finishes its install first (Remove stock CarPlay): the package needs about 2,002 KB of flash, and a
  trial adapter has 1252 KB.
- **Updating from 2.7.0 or older: two steps.** The published v2.7.1 package first (FROM_MIN 1.0.1; 2,467 to 3,349 KB by
  version), then v3.0.0 once 2.7.1's trial has committed. Carlink 4.00 says "Step 1 of 2"; from a stick it is two passes.
  Handed v3.0.0 first, every published updater refuses it at FROM_MIN with nothing changed. The installer image stays
  one step from any version (about 3.9 MB from 1.0.x, 3.5 MB from 2.0.0 to 2.7.0, 2 MB from 2.7.1).
- **The link's files on flash:** /etc/ocbm/wifi_link (the link key; the hotspot's name and its WPA key's hash, or mode
  ap's band), wifi_link_channel, wifi_link_bssid, wifi_link_sta and wifi_session.yaml (the last host's config, for M2).
  Going back to stock removes them; OCBM_WIFI_RESET on a stick removes the link, and offers no set-up network after it
  (the link is set up again over USB). /etc/ocbm/wifi_selfstart_off turns M2 off. /etc/ocbm/wifi_setup_off, written at
  every start, keeps the set-up network off.
- **2.4 GHz:** with a link set up, IW416 adapters run with the radio's energy detect off (`ocbmd edmac`, once per driver
  load). For US vehicles only: the owner's scope of 1 Dec. Adapters with no link keep the firmware's default.
- **The AP's name and the fallback:** in the hotspot mode, on a channel other than its own, the AP is
  `CarLink-xxxx-Ch<channel>` with the same passphrase, so phones and Wi-Fi lists see a second name. A phone that does
  not join within 35 s of a 0x5703 naming the link's channel has the hotspot link given up (/tmp/wifi_link_fallback,
  tmpfs; a host's CT_STOP or a new MGMT_WIFI_LINK ends it), and with no host attached on any transport within 60 s it
  lapses (/tmp/wifi_link_fallback_lapsed, tmpfs: no fallback again until a reboot or a new MGMT_WIFI_LINK);
  `link_join_secs` (/tmp first, then /etc/ocbm) is the bench's switch.
- **With no link set up** nothing of the link runs, but a scan from Carlink 4.00's picker (FORCE) restarts CarPlay for
  about 15 to 20 s. No adapter offers M3's set-up network (off in 3.0.0).
- **Going back to stock from a finished adapter wipes its paired phones.** Forget the adapter (CarLink-xxxx) on each phone
  first, and pair them again afterwards.

## Benches

- **2 Dec 2026, the dev adapter, wifi-link ada0a33** (the first review's fixes and the prune counted at 0.8; before
  28b4ac5: no AP name per channel, no wait for the AP before the 0x5703, no fallback). Sitting 1, a stock conversion
  from a stick with the 3.0.0 installer image: the adapter restored to stock, the stock updater ran the image by
  itself; the install's lines "flash: 1728 KB free, ~2050 KB more after making room, OCBM needs 3257 KB + 384 KB spare"
  and "flash after making room: 3820 KB free"; the self-test passed; 672 KB free in the trial; the set-up network off
  at the first start; CarPlay up in the trial; Remove stock CarPlay completed. Sitting 2, the main upgrade path: the
  published installer-2.7.1, made final (4,132 KB free), then the release-form package (`--from` 2.7.1 alone; need_kb
  1977 at that commit) through Carlink's own update path, over USB (2.7.1 has no Wi-Fi link): "updating 2.7.1 ocbm
  7012dcf to 3.0.0 ocbm ada0a33: 14 files, ~1593 KB on flash; 4132 KB free", committed 26 s after the send; then a
  Wi-Fi link set-up worked (the station joined, the AP followed, the phone joined in 3.7 s). From ada0a33 to 7c21bcf
  the installer's stages, once.sh, the packers and the payload's other scripts are unchanged; btd, ocbmd,
  radio_ap_up.sh, radio_hal.sh and wifi_sta.sh changed (28b4ac5 to 6372e61, then the second review). The owner's
  decision: these measured figures, and the join race as a known limit, stay out of v3.0.0.md and installer-3.0.0.md.
- **In the vehicle, OCBM d25cbf6 (bench_wifi26):** 2 Dec with Carlink 3.36 and the phone off Wi-Fi, the AP's name per
  channel worked; 3 Dec with 3.37, Carlink's own restart (CarPlay over Wi-Fi about 31 s after Send, the phone joined
  `-Ch6` 1.4 s after the hand-off, no fallback) and USB direct (What shipped, Carlink). The fallback has never fired on
  hardware.
- **bench_wifi27 (7c21bcf), the release's programs:** built on the Mac; its bench on the dev adapter is owed (Before
  merging). Nothing of 7c21bcf has run on hardware.

## Before merging

- [x] The release set's programs byte-identical to bench_wifi27's (the Mac's bench_wifi27, "3.0.0 ocbm 7c21bcf"): btd
  32c404a5, ocbmd 481b6e8a, ocbm-wpa_supplicant 1e964621, carplayd
  c59dd2fe; 2.0.0's builds: iap2d 69bcbdaa, iap_role_switch 7b8e00e9. bench_wifi27 differs from the
  vehicle-tested bench_wifi26 ("3.0.0 ocbm d25cbf6") in btd, ocbmd and wifi_sta.sh only, the second review's fixes
  (37d6d38 to c82d96a), to be checked from the two builds: radio_hal.sh, radio_ap_up.sh, session_supervisor.sh, iap2d,
  iap_role_switch, carplayd and the supplicant as bench_wifi26 has them. Against bench_wifi24's (8a8c92d: btd
  9a2465d2, ocbmd 34c33e8e, ocbm-wpa_supplicant 1e964621, carplayd c59dd2fe, 2.7.1's), 28b4ac5 to 6372e61 and then
  0f006c3 change btd and ocbmd and each add a constant to crates/box-common, which carplayd links too: carplayd must
  still be 2.7.1's (v3.0.0.md's 13 files and "unchanged" count on it). Commits after 7c21bcf, if any, change only
  tests and docs. Built from 3ec9858: btd 32c404a5, ocbmd 481b6e8a, carplayd c59dd2fe,
  ocbm-wpa_supplicant 1e964621, all four byte for byte bench_wifi27's (build_rel300.sh, 4 Dec). The two bench builds
  compared on 3 Dec: their images differ in btd, ocbmd, wifi_sta.sh, VERSION, SHA256SUMS and BUDGET alone.
- [x] The release build bears that out (4 Dec: 34 files identical, those two differ): the release image's tmp/ocbm and bench_wifi27's differ in VERSION ("3.0.0 ocbm
  3ec9858" for "3.0.0 ocbm 7c21bcf") and SHA256SUMS (VERSION's line) alone, file for file, so its BUDGET is
  bench_wifi27's 3,280 KB, which installer-3.0.0.md gives (BUDGET counts usr/ and script/ alone). The image carries no
  README or docs (tools/make_ocbm_installer.sh: the programs, the scripts, the installer's stages, its lists, VERSION,
  BUDGET, SHA256SUMS and the four NOTICE files from ccpa/, unchanged since ada0a33).
- [ ] bench_wifi27 on the dev adapter: run in part on 4 Dec (Result, below). It must show: with no
  link, the hand-off (0x5703) at once and CarPlay as before; a forced fallback with no host attached lapses 60 s after
  its flag (ocbmd's line, /tmp/wifi_link_fallback_lapsed, a keeper again) and Carlink without the bridge comes back
  over Wi-Fi; a fallback with a host attached (over USB, or a CT_SUBSCRIBE while the flag stands) stays, with no
  lapse; a new link set-up removes the lapse marker (btd's next 0x5703 on the link's channel arms its watch again). The
  flag written over the console (docs/ops/02_TESTING.md) moves no AP; after a real fallback the AP runs on sta0 and the
  keeper waits for it to go, at the end of the session then running (What shipped, the second review), which shows
  only with the AP moved as well (`sh /script/radio_hal.sh wifi_link_fallback` after the flag runs btd's radio step).
  Result: 4 Dec, the dev adapter updated from d25cbf6 to 7c21bcf through Carlink's updater (3 files placed,
  committed, CarPlay 83 s after the send). PASS with no link: the phone on the AP about 1 s after identification, no
  wait at the 0x5702. PASS in the Hotspot mode on a 2.4 GHz network (channel 6): the AP followed, named -Ch6, and the
  phone joined 1,251 ms after the 0x5703. PASS a real fallback, the first on hardware (`link_join_secs` 10, the
  phone's Wi-Fi turned off): the link given up after 10 s, the keeper stopped, the AP serving on sta0 on channel 36 in
  3,610 ms, the phone paged at once, ocbmd's `a host is subscribed over USB while btd's fallback stands: it stays`, no
  lapse more than 60 s later, and with the phone's Wi-Fi back on CarPlay on the AP's own channel. PASS Reset
  connection (CT_STOP) ended the fallback: the station back on channel 6, the AP following, the phone joined 1,495 ms
  after the 0x5703. NOT RUN: the lapse with no host attached and its marker cleared by a new set-up. On the Mac's USB,
  with no Carlink running, the adapter logged a USB host's HELLO about 20 s into every start and took a USB-only
  start, so it never ran without a host (the sender on the Mac was not found); a charger would have powered it
  host-less. The owner chose to merge without that step (4 Dec). Not run either: the fallback at its shipped 35 s.
- [x] CI green on the release's head. On 86ef9d0 Rust and the Shell suites passed. On 7c21bcf Rust passed, and the
  Shell suites' macOS job passed on its re-run (the first try got no hosted runner and was cancelled after 15 minutes).
- [x] The package built `--from` 2.7.1's published sums alone ("2.7.1 ocbm 7012dcf"): VERSION "3.0.0 ocbm 3ec9858",
  FROM_MIN 2.7.1, 14 files (13 plus retired.list), need_kb 2002, trial=no. Package
  1b8fcf641740cb10b52fb40acff04972ecf836d001807622c1e3f1dd9b3e0c30 (1,150,894 B). Image
  8560ddbe62751b45f78833394a042d080c1e06eb477a82fcb2a18683ea26a8fa (2,740,910 B). (Sitting 2's, built so at ada0a33: 14 files, need_kb 1977; Benches.)
- [x] The package against every published version's own updater (check_pkg.py, 4 Dec, offline): 1.0.1 to 2.7.0 refuse
  it at FROM_MIN, nothing written (the file check would refuse it there too); 2.7.1's places it, 14 files. On hardware so far: 2.7.1's placed ada0a33's (Sitting 2).
- [ ] The two steps benched on an adapter on 2.7.0 or older, over USB and from a stick, with the free flash before and
  after each step (docs/ops/04_OPEN_ITEMS.md, "Two-step updates from 2.7.1"). Sitting 2 (ada0a33) ran step 2 alone,
  over USB through Carlink, on an adapter put on 2.7.1 by installer-2.7.1 (4,132 KB free before it; the free flash
  after it is not in its record): no adapter on 2.7.0 or older, no step 1, no stick.
- [ ] Licences. Done on wifi-link (62b18a2): the image's NOTICE.wpa_supplicant
  (ccpa/wpa_supplicant/wpa_supplicant.NOTICE) carries wpa_supplicant's README (its BSD terms; COPYING only points there)
  and libnl's notice, source and rebuild steps and its COPYING (the LGPL-2.1), word for word as the pinned archives have
  them (tools/build_wpa_supplicant.sh refuses to build otherwise), and NOTICE.md names wpa_supplicant and libnl. On
  2 Dec, the owner's decisions: the supplicant's zig pinned, 0.17.0 (9b41527: the zig its 24 Nov build's own cache
  records; built again at the pin, byte-identical, 1e964621), and musl's notice (70c5f75): ccpa/musl/musl.NOTICE holds
  musl's COPYRIGHT (MIT) word for word as zig 0.17.0 carries it (musl 1.2.5), as tmp/ocbm/NOTICE.musl in every image,
  not placed (0 KB on flash; the image about 2.2 KB larger; the packages unchanged). ocbmd, btd, carplayd and the
  supplicant link zig 0.17.0's musl (their .comment: its clang and LLD 22.1.8, no object of Rust's own musl libc.a);
  iap2d and iap_role_switch are 2.0.0's builds, made with another zig (their .comment: clang and LLD 21.1.0), whose
  musl version is not recorded here. The Rust programs' notice (86dedc0, f3f387e, bee9056): ccpa/rust/rust.NOTICE, the
  image's tmp/ocbm/NOTICE.rust, not placed. At publishing: the image holds tmp/ocbm/NOTICE.wpa_supplicant,
  tmp/ocbm/NOTICE.musl and tmp/ocbm/NOTICE.rust, and both source archives and NOTICE.rust are attached to both releases,
  as listed above.
- [ ] A bench of the first release review's script fixes (c4026e3, cd5bf6a; no program changed): a fresh install's
  first start and the update's first trial start from 2.7.1 each write /etc/ocbm/wifi_setup_off, no set-up network
  (`[ocbmd] setup: no set-up network (/etc/ocbm/wifi_setup_off)`), and OCBM_WIFI_RESET from a writable stick and from
  one mounted read-only (one line, no repeats). Sitting 1 (ada0a33) saw the set-up network off at a fresh install's
  first start; Sitting 2's record says nothing of the update's first trial start; OCBM_WIFI_RESET was not run.
- [x] The installer image's room on a stock adapter (installer-3.0.0.md, Known limits). At 0.7 once.sh's count of the
  extras it removes refused the one stock adapter measured (about 3,470 KB in all against the 3,641 KB the image then
  needed, BUDGET 3,257 plus the 384 spare), though the room really there after the removal (3,760 KB) fits. The owner's
  decision of 2 Dec: count them at 0.8 (wifi-link ada0a33; that adapter freed 0.81 of their 2,560 KB by du), and bench
  a full stock conversion with the 3.0.0 image on the real adapter before release. A dry build's own once.sh at that
  adapter's figures (1,680 KB free, its prune 2,560 KB by du) now passes the check ("~2048 KB more", 3,728 KB in all),
  where 9aa6504's refused it. Done 2 Dec on the dev adapter with the image at ada0a33 (Sitting 1, Benches): its
  "flash:" line, 3,820 KB after the prune, 672 KB free in the trial. The owner's decision keeps those figures out of
  the public texts: installer-3.0.0.md keeps the 28 Oct figures and its estimate for the trial (about 600 KB). At
  7c21bcf BUDGET is 3,280 KB, 3,664 KB in all, which both counts still cover (28 Oct's 3,728 KB, Sitting 1's about
  3,778 KB); once.sh and the installer's stages are as ada0a33 has them.
- [x] The docs that called the 2.4 GHz energy detect "the owner's decision before any release" record the 1 Dec decision
  (shipped as is, US vehicles only, no regional variants): wifi-link 45c6284, with one sentence in its README; both OCBM
  release texts here say it in one sentence too.
- [x] [400] pins v2.7.1's package (FROM_MIN 1.0.1, need_kb 3349), v3.0.0's (FROM_MIN 2.7.1, need_kb 2002) and
  installer-3.0.0's image; check_pins.py; the Mac's gate. Done 4 Dec at 18af8d9: every pin equals the release files,
  and the gate passed with 1668 app tests and 42 bridge tests (two tests that read a single pin now state both).
- [ ] Scott OKs the release texts and gives the go. The Mac merges both PRs (OCBM wifi-link, "OCBM 3.0.0: ...", and
  Carlink's), publishes v3.0.0 and installer-3.0.0 with gh from `releases/` (drafts first), and tags v400 from
  `releases/carlink-v400.txt`.
- [ ] After publishing: the published assets' sha256s and sizes equal [400]'s pins, fromMin 2.7.1 for v3.0.0 and 1.0.1
  for v2.7.1, needKb from each package's ROOM. One connect with v400's minified release APK on each road: Hotspot,
  Adapter's Wi-Fi, USB.
- [ ] A vehicle check after the release.
- [ ] release-notes-3.0.0 merged to main by PR (merge commit).
