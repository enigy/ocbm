# The Wi-Fi link: release notes draft (1 Dec 2026: OCBM 3.0.0 and Carlink 4.00, not merged)

OCBM 3.0.0 and Carlink 4.00 (v400, versionCode 400). Nothing here is released yet. A major release: the owner's decision
of 1 Dec 2026. The notes for 2.6.0 and 3.20, released 15 Nov, are this file at 8e43aea; 2.6.1 to 2.7.1 and 3.21 to 3.31
have their release texts in `releases/` only.

## What shipped

- **OCBM 3.0.0: `wifi-link`** (a merge-commit PR to main, "OCBM 3.0.0: ..."; the release files are the Mac's build from
  <COMMIT>, main's merge commit). The changes are ff18b22 to 8a8c92d, 113 commits on 2.7.1 (main 440a0ad; v2.7.1 is
  7012dcf), then the two-step text named 3.0.0 (4ab1c30), the macOS CI's list (d1a18c2) and the version (30aa391,
  ccpa/installer/VERSION and MIGRATING.md's label), then the supplicant's notice (62b18a2:
  ccpa/wpa_supplicant/wpa_supplicant.NOTICE, wpa_supplicant's BSD terms and libnl's LGPL-2.1, the image's
  NOTICE.wpa_supplicant beside the payload, not placed) and the 2.4 GHz decision recorded (45c6284: the docs, the README
  and ocbmd's edmac.rs comment, its lines kept) and the set-up network's limit on the IW416 in the protocol doc
  (74b4621), then the owner's licence decisions of 2 Dec: the supplicant's compiler pinned (9b41527: zig 0.17.0 in
  tools/build_wpa_supplicant.sh, which refuses another; a build at the pin byte-identical to the benched supplicant),
  musl's notice (70c5f75: ccpa/musl/musl.NOTICE, musl's COPYRIGHT as zig 0.17.0 carries it, the image's NOTICE.musl
  beside the payload, not placed) and two doc corrections (fe7f443: the hidden hotspot found by its name, README's
  "(hotspot)"). The benched build is 8a8c92d; nothing after it changes a program or a payload script. Opt-in: with no
  Wi-Fi link set up nothing of the link runs (its AP on `sta0`, as in 2.7.1), but for the exceptions under Upgrade
  notes.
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
  - M3, the set-up network with no USB, OCBS v1 and its 4-digit code (674f6fa, 6d2b32a, a8cd03a, 5b4bf25, 769be05),
    on a never-used adapter only, OCBM_WIFI_RESET on a stick the one way back: built, not benched;
  - the IW416's 2.4 GHz energy detect off with a link set up (4ec3555, `ocbmd edmac`, ADDENDUM 29);
  - MGMT_WIFI_SCAN, the networks the adapter's station hears (5837d86, c55b93d, 95f9190): LAST, FRESH and FORCE, and
    BUSY_AP, where a forced scan restarts CarPlay, never during a call;
  - a serializing USB driver (efd851f, 664072b, d141d77, 5ed6b6e): a USB host's HELLO restarts ocbmd for one USB-only
    start, which goes back to Wi-Fi hosts once its host has stopped and USB is quiet;
  - the AP's safety net (8d8adf0, 1c8b08f, 1a0646b): hostapd known by its own name, each bring-up's outcome in the box
    log, and wifi_ap_rescue once a handoff (the 29 Nov vehicle boot with no AP);
  - going back to stock and the self-test (061e30c, 609f351, 184bdb4, daf3427): the link's files go with OCBM, its key
    and the hotspot's first; `ocbmd wpa` is no daemon to the self-test;
  - updates (ad0be08, e015917, 5f51a85): final_kb 3950, the release package from 2.7.1 alone, two steps for older
    adapters, and its guards.
  Protocol additions, nothing retired: MGMT_WIFI_LINK 0x0E, MGMT_WIFI_SCAN 0x0F, CAP_WIFI_LINK 0x800, CAP_WIFI_SCAN
  0x1000, MGMT_INFO's `wifi_link`.
- **Carlink 4.00 (v400): `wifi-link`, 101 commits on 3.31 (8f5bdd8) at d389565 (dbc5290 on 1 Dec, then the README's and
  SECURITY's Wi-Fi link texts; 7fb2d72 is its [335] 3.35, the Wi-Fi link test build), plus the [400] commit** (version
  4.00; the v2.7.1, v3.0.0 and installer-3.0.0 pins). It is v331 plus:
  - Adapter connection: Wi-Fi, USB direct (609a149) or USB bridge; the Wi-Fi link's two modes, Hotspot and Adapter's
    Wi-Fi (e05f1d7, eb843ce, 504afba to ae61e85, f0ae407, 948a429, 4b44415, 2574802), and the set-up with no USB
    (3d489f7, 5caa6bd, f129518; offered in Settings with no session, but it cannot reach an IW416 adapter: below);
  - the hotspot picker from the adapter's own scan, Refresh scanning anyway (63b9778, 32571a7, c8180dc, 386bb22,
    c86b9b9, 4344546, 8e3dc16, 3bd257f, 8c6925b);
  - the set-up kept across a switch to USB (0590648), the road and status lines (d1b7206, 8aedb65, a533e92, ecd925b,
    3ed1f66), Wi-Fi first, then USB (b5f3dd8, e8b12f4, 23355e6, 5ecda91), the dead-link rule 6 s (0169e95);
  - audio catch-up after a link stall (c972741, 3cc9b1f);
  - two-step adapter updates (faa88a0, f374072, dc62a4c);
  - Settings: Adapter Config, Bridge Config and About (d0e6a02, 6ed95cd, a66f91c);
  - the README's Wi-Fi link sections, with the owner's step for an iPhone that won't join after a switch to Hotspot
    (79a03f1, 9aa8ff8), its first set-up needing USB (d389565), and SECURITY's Wi-Fi link (d6120ad).

## Not in this release

- The Wi-Fi link's unbenched parts (docs/ops/04_OPEN_ITEMS.md, its item): mode ap's CarPlay and head unit together on
  one 2.4 GHz channel over long drives, the band trial's 180 s, a serializing driver's fresh read on the vehicle's
  module, the 6 s rule against a head unit's own scan, M2's phone audio with no host attached.
- M3 on IW416 adapters, the ones OCBM ships on: it cannot work today. Its set-up network runs on 2.4 GHz channel 6 only
  with no link set up (radio_hal.sh do_setup_ap_on), so without the energy-detect fix, which every path sends only with
  a link (radio_ap_up.sh, radio_hal.sh's scan, the keeper), and the 28 Nov bench saw no beacon at 2.4 GHz without it;
  M3 itself was never benched. Carlink's README now says the first set-up needs USB (d389565); Carlink's Settings still
  offer "Set up over the adapter's Wi-Fi" with no session, and on such an adapter it ends in "No set-up Wi-Fi was
  joined": the owner's call whether 4.00 hides it.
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

- `releases/v3.0.0.md`: release v3.0.0, "OCBM 3.0.0", with four assets: ocbm-update-3.0.0.tgz,
  ocbm-update-3.0.0.tgz.sha256, wpa_supplicant-2.11.tar.gz and libnl-3.12.0.tar.gz. New: the package carries
  `ocbm-wpa_supplicant` (BSD and LGPL-2.1, licences in the notes) and not carplayd, so the fdk-aac source is not
  attached to it.
- `releases/installer-3.0.0.md`: release installer-3.0.0, "OCBM 3.0.0 installer image", with five assets:
  A15W_Update.img, A15W_Update.img.sha256, fdk-aac-2.0.3.tar.gz, wpa_supplicant-2.11.tar.gz and libnl-3.12.0.tar.gz.

Both bodies name their files ("Files on this release") before the licences. The two archives are attached as
`scratchpad/wpa/dl` holds them, byte for byte the ones the build used (the pins below); fdk-aac-2.0.3.tar.gz as for
2.5.0. Both name musl too (2 Dec: MIT, its COPYRIGHT in full, word for word as zig 0.17.0 carries it, which the image
holds as NOTICE.musl) for the programs zig links it into, with no source attached (it is in zig, lib/libc/musl), and
the zig the supplicant's rebuild needs, 0.17.0, pinned in `tools/build_wpa_supplicant.sh`.
- `releases/carlink-v400.txt`: Carlink v400's annotated tag message (`git tag -a v400 -F releases/carlink-v400.txt`).
  Its subject is the release title and its body the notes; the workflow adds the commit list. The tagged commit's
  subject starts "[400]".

They hold two placeholders for the Mac's build: <COMMIT> (three times in each OCBM text) and <NEED_KB> (twice in
v3.0.0.md). The two source archives are the ones `tools/build_wpa_supplicant.sh` pins (SHA-256
912ea06f... and fc51ca71...).

The figures in them come from the docs: the step 1 needs (2,467 to 3,349 KB, docs/ops/00_BUILD_AND_DEPLOY.md), a final
adapter's 4.2 to 4.7 MB free, the forced scan's 15 to 20 s without CarPlay, M2's 180 s and 60 s, the band trial's 180 s.
A dry build of the package at 30aa391 with the benched 8a8c92d programs (`--from` the published v2.7.1 package's sums):
"3.0.0 ocbm 30aa391", FROM_MIN 2.7.1, 14 files (13 plus retired.list), need_kb 1974, trial=no; its SHA256SUMS equal
the payload sums of the benched 8a8c92d image, file for file.

## Upgrade notes

- **Updating from 2.7.1:** Carlink 4.00 offers it in the app (Settings › Adapter Config). An adapter still in its
  install trial finishes its install first (Remove stock CarPlay): the package needs about <NEED_KB> KB of flash, and a
  trial adapter has 1252 KB.
- **Updating from 2.7.0 or older: two steps.** The published v2.7.1 package first (FROM_MIN 1.0.1; 2,467 to 3,349 KB by
  version), then v3.0.0 once 2.7.1's trial has committed. Carlink 4.00 says "Step 1 of 2"; from a stick it is two passes.
  Handed v3.0.0 first, every published updater refuses it at FROM_MIN with nothing changed. The installer image stays
  one step from any version (about 3.9 MB from 1.0.x, 3.5 MB from 2.0.0 to 2.7.0, 2 MB from 2.7.1).
- **The link's files on flash:** /etc/ocbm/wifi_link (the link key; the hotspot's name and its WPA key's hash, or mode
  ap's band), wifi_link_channel, wifi_link_bssid, wifi_link_sta and wifi_session.yaml (the last host's config, for M2).
  Going back to stock removes them; OCBM_WIFI_RESET on a stick removes the link and offers M3 at the next power-up.
  /etc/ocbm/wifi_selfstart_off turns M2 off.
- **2.4 GHz:** with a link set up, IW416 adapters run with the radio's energy detect off (`ocbmd edmac`, once per driver
  load). For US vehicles only: the owner's scope of 1 Dec. Adapters with no link keep the firmware's default.
- **With no link set up** nothing of the link runs, but a scan from Carlink 4.00's picker (FORCE) restarts CarPlay for
  about 15 to 20 s, and a never-used adapter offers M3's set-up network 20 s into a start with no host.
- **Going back to stock from a finished adapter wipes its paired phones.** Forget the adapter (CarLink-xxxx) on each phone
  first, and pair them again afterwards.

## Before merging

- [ ] The release set's programs byte-identical to the benched 8a8c92d's (the Mac's bench_wifi24): btd 9a2465d2, ocbmd
  34c33e8e, ocbm-wpa_supplicant 1e964621, carplayd c59dd2fe (2.7.1's, unchanged); 2.0.0's builds: iap2d 69bcbdaa,
  iap_role_switch 7b8e00e9. Built from <COMMIT>: btd <BTD_SHA256>, ocbmd <OCBMD_SHA256>, carplayd <CARPLAYD_SHA256>,
  ocbm-wpa_supplicant <WPA_SHA256>.
- [ ] The package built `--from` 2.7.1's published sums alone ("2.7.1 ocbm 7012dcf"): VERSION "3.0.0 ocbm <COMMIT>",
  FROM_MIN 2.7.1, 14 files (13 plus retired.list), need_kb <NEED_KB>, trial=no. Package <PKG_SHA256> (<PKG_SIZE> B).
  Image <IMG_SHA256> (<IMG_SIZE> B).
- [ ] The package against every published version's own updater (check_pkg.py): 1.0.1 to 2.7.0 refuse it at FROM_MIN,
  nothing written; 2.7.1's places it.
- [ ] The two steps benched on an adapter on 2.7.0 or older, over USB and from a stick, with the free flash before and
  after each step (docs/ops/04_OPEN_ITEMS.md, "Two-step updates from 2.7.1").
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
  musl version is not recorded here. At publishing: the image holds tmp/ocbm/NOTICE.wpa_supplicant and
  tmp/ocbm/NOTICE.musl, and both source archives are attached to both releases, as listed above.
- [x] The docs that called the 2.4 GHz energy detect "the owner's decision before any release" record the 1 Dec decision
  (shipped as is, US vehicles only, no regional variants): wifi-link 45c6284, with one sentence in its README; both OCBM
  release texts here say it in one sentence too.
- [ ] [400] pins v2.7.1's package (FROM_MIN 1.0.1, need_kb 3349), v3.0.0's (FROM_MIN 2.7.1, need_kb <NEED_KB>) and
  installer-3.0.0's image; check_pins.py; the Mac's gate.
- [ ] Scott OKs the release texts and gives the go. The Mac merges both PRs (OCBM wifi-link, "OCBM 3.0.0: ...", and
  Carlink's), publishes v3.0.0 and installer-3.0.0 with gh from `releases/` (drafts first), and tags v400 from
  `releases/carlink-v400.txt`.
- [ ] After publishing: the published assets' sha256s and sizes equal [400]'s pins, fromMin 2.7.1 for v3.0.0 and 1.0.1
  for v2.7.1, needKb from each package's ROOM. One connect with v400's minified release APK on each road: Hotspot,
  Adapter's Wi-Fi, USB.
- [ ] A vehicle check after the release.
- [ ] release-notes-3.0.0 merged to main by PR (merge commit).
