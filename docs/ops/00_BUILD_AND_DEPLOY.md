# Build, footprint and deployment

> **STATUS:** CURRENT · single owner for this topic. Consolidated 2026-08-31 from pre-consolidation docs 05; the originals are in git history and in the 2026-08-31 backup. Correct this file in place — do not add a sibling.

How the box binaries are built, what they cost in flash/RAM, and how they are pushed.

## Build footprint

<!-- absorbed: ../ops/00_BUILD_AND_DEPLOY.md -->

### Toolchain

- **Box (armv7)** — target `armv7-unknown-linux-musleabihf`, **static (musl)**. The Rust daemons
  cross-build with `cargo zigbuild --release --target armv7-unknown-linux-musleabihf` (zig serves as
  the C cross-linker); `carplayd` additionally needs `FDK_AAC_PREFIX=$PWD/scratchpad/fdk/install` for
  its eld-codec. C probes use `zig cc -target arm-linux-musleabihf -static -Os -s`. Size profile below.
- **Host** — the host app is Carlink (enigy/carlink, Kotlin/Gradle, built and gated in its own
  repository). `host/ocbm-host` is native **Rust** (`rusb`) for the bench, and "`ocbm-rescue`" is a
  *role* of that same binary (`ocbm-host console`), not a separate build. When `crates/ocbm-proto`
  changes, refresh Carlink's copy (`proto/ocbm-proto.lib.rs`) and run its `tools/proto_check.py`.
  - **Emulator constraint:** exactly ONE AVD instance may run at a time. It holds the USB
    passthrough claim on the adapter (vendor id `0x1314`), and a second instance fights it for the
    claim. Reshape the running device with `wm size` / `wm density` instead of booting a second AVD.

Rust size profile (`Cargo.toml`) — size-first everywhere **except** the per-frame hot paths:
```toml
[profile.release]
opt-level = "z"      # optimize for size
lto = true
panic = "abort"      # no unwinding
codegen-units = 1
strip = true

## Five per-package overrides opt OUT of size-first because they sit on the per-frame
## critical path (ChaCha20-Poly1305 on every 4K video + audio frame, ocbm-proto's
## Reassembler, receiver's A/V forwarding). Paired with target-cpu=cortex-a7 in
## .cargo/config.toml. NOTE this is SCALAR: the armv7 musl target spec carries an
## explicit -neon that target-cpu does not override, so nothing we ship is vectorized.
[profile.release.package.chacha20]
opt-level = 2
[profile.release.package.poly1305]
opt-level = 2
[profile.release.package.chacha20poly1305]
opt-level = 2
[profile.release.package.ocbm-proto]
opt-level = 2
[profile.release.package.receiver]
opt-level = 2
```
The size cost of those five lands almost entirely in `carplayd` — the only binary carrying crypto
**and** full A/V forwarding. `Cargo.toml` is the authority; this is a quote of it.

### Storage budget (the box has very little)

- Flash: **16 MB** SPI NOR — `mtd0` uboot 256 K / `mtd1` kernel 3328 K / `mtd2` **rootfs 12800 K
  (jffs2)**. Partition sizes are fixed by the vendor kernel/U-Boot.
- Live free after stripping riddleBox: **~6 MB** on the jffs2 rootfs. jffs2 **compresses on write**,
  so compressible binaries consume less on-media than their raw size.
- RAM: **128 MB**, ~107 MB free (tmpfs) — a real staging option.
- The one-file install on a STOCK unit (measured on a factory adapter, 2026-10-28): 1,680 KB free
  on stock; the HiCar/Mirror/web extras the prune deletes are 2,560 KB by `du` (once.sh's log: "~1792
  KB more" at 0.7), and deleting them left 3,760 KB free, 2,080 KB more: 0.81 of their size (net of
  the `/etc/ocbm` files the backup step writes first); that day's OCBM payload took 2,568 KB on jffs2
  (whole-file gzip says 2,119 KB, but jffs2 compresses 4 KiB pages); **1,256 KB free** during the
  trial, with stock kept. `tools/make_ocbm_installer.sh` writes the payload's jffs2 estimate into the
  image (`BUDGET`: the model plus 5%, 2,644 KB then against the 2,568 measured). once.sh checks the
  room twice. Before it changes anything it counts the extras at 0.8 of their size by `du` (0.7 until
  2 Dec 2026, the owner's decision: 0.7 refused 3.0.0 on that adapter) and refuses, with nothing
  changed, a unit whose free flash plus that count is short of `BUDGET` plus 384 KB. After deleting
  them it measures, and short of the same figure it stops before placing anything: stock still
  starts, the extras are gone (Carlinkit's own image puts back what it ships; the stick's
  `OCBM_BACKUP` holds all of it). 3.0.0's image (`BUDGET` 3,257 KB) needs 3,641 KB after the
  deletion: on that adapter the count makes 1,680 + 2,048 = 3,728 KB, the deletion gave 3,760, about
  120 KB to spare, and the trial has about 600 KB free (an estimate, unmeasured: 3,760 less 3,257 at
  the 0.97 of `BUDGET` the 28 Oct payload took), against 1,256 with 28 Oct's payload. Finishing the
  install (Carlink: Remove stock CarPlay) frees about 2.9 MB more (the same adapter final, 31 Oct:
  4,176 KB).
  A `--dump` stock restore gave it 1,728-1,732 KB free on stock (31 Oct), about 50 KB above the
  factory flash's 1,680. On a unit an earlier try left OCBM files on (a revert, or a try a power cut
  stopped part way), once.sh removes them, half-written `.new` files included, before it measures:
  counting them at 0.6 of their size, and the `.new` not at all, refused the dev adapter's retry
  after a cut mid-place (3 Nov: 2,188 KB free and "about 732 KB more", while the cut try's files held
  ~1,620 KB).

### Update packages: the room they need, and two steps from 2.7.1

**What an update needs, and why.** An update (`ccpa/installer/ocbm_update.sh`, which `ocbmd` runs on `MGMT_UPDATE` and the
dispatcher runs for a package on a stick) writes each file that changes beside the one it replaces, and keeps the old one
as `<file>.prev` until the new version passes its trial (the start-up self-test, then an answer to a host), so it can
always put the old version back; the `.prev` copies go when it commits. While it runs the flash holds both: the adapter
needs free flash for the files that differ from what it runs, at about 0.7 of their size (JFFS2 compresses them), plus
384 KB kept spare, and short of that it refuses and changes nothing. `tools/make_ocbm_update.sh` counts the same for the
OLDEST version a package updates from and writes it as `need_kb` in the package's `ROOM`; a build over `final_kb` fails,
and one over `trial_kb` is marked `trial=no` (`ccpa/installer/update_budget`).

**Free flash, measured.** A factory adapter in its install trial, stock CarPlay kept: 1,252 KB (28 Oct, that day's payload,
`BUDGET` 2,644 KB); with 3.0.0's image about 600 KB on the same adapter (estimated above, `trial_kb` in `update_budget`;
the stock install's bench measures it). A final adapter:
4,216-4,668 KB on published versions outside update trials, about 4,224 KB on published 2.7.1 (the owner's unit;
corrected 1 Dec 2026: the 3,524 KB noted in `update_budget` on 30 Nov was read while it ran a Wi-Fi-link bench build with
`ocbm-wpa_supplicant` on it). So a final adapter typically has about 4.2-4.7 MB free. Every release package so far has
been `trial=no`: a trial adapter finishes its install first (Carlink: Remove stock CarPlay).

**Release packages update in two steps (the owner's decision, 1 Dec 2026).** The 3.0.0 package names 2.7.1's
published sums alone: the installer-2.7.1 image's `tmp/ocbm/SHA256SUMS`, or the v2.7.1 package's, with the `VERSION`
beside them (`2.7.1 ocbm 7012dcf`).

    tools/make_ocbm_update.sh --from <2.7.1's SHA256SUMS> [OUT_DIR]

Build the supplicant first (`tools/build_wpa_supplicant.sh`, into the gitignored `scratchpad/wpa/install`): both packers
refuse a payload without `ocbm-wpa_supplicant` (the release review's R3, 2 Dec 2026: before, a checkout where it had
not been built left it out with one stderr line, and a release built there would have shipped a hotspot mode that never
joins), and the update packer checks the payload list it publishes for it. A bench build without it asks for that by
name, `OCBM_BENCH_WITHOUT_SUPPLICANT=1`, and each packer then says loudly that it is no release.

It carries only what changed since 2.7.1, its FROM_MIN is 2.7.1, its `need_kb` is a 2.7.1 adapter's figure, and the build
says "adapters on older OCBM update to 2.7.1 first". An adapter on 2.7.0 or older takes the published v2.7.1 package
first (step 1; it updates from 1.0.1), then 3.0.0's (step 2). Each step is an update of its own, with its own trial,
and step 1's `.prev` copies are gone once it commits, before step 2 needs its room. Every version before 2.7.1 takes two
steps. A release after 3.0.0 stays at two steps by keeping FROM_MIN 2.7.1 (`--from` 2.7.1 and each published version after
it); moving it is the owner's call. The 3.0.0 release text says so: an update package for adapters on OCBM 2.7.1, once
their install is final; adapters on 2.7.0 or older install v2.7.1 first; "Updates from 2.7.1 (FROM_MIN 2.7.1)".

`make_ocbm_update.sh` guards the case. A package whose FROM_MIN leaves published versions behind must have a published
FROM_MIN (their first step), and each `--from` must be that release's own sums: the commit in the `VERSION` beside them
must have the release tag's tree. A bench build keeps the last published number (`2.7.1 ocbm <commit>`), and a package
built from its sums would be refused by an adapter on the real 2.7.1 for any file those sums let it leave out.

Peak free flash each route needs, in KB, the 384 KB spare included. Verified 1 Dec 2026 from the published sums, the
published v2.7.1 package and the Mac's bench build of `6993910` (this branch's payload); the 3.0.0 release build's `ROOM`
gives its own figure.

| Adapter on | One step: today's payload from it (about what the installer image needs as an update) | Step 1: the v2.7.1 package | Step 2: from 2.7.1 |
|---|---|---|---|
| 1.0.1 | 3,917 | 3,349 | 1,967 |
| 1.0.2-1.0.4 | 3,908 | 3,340 | 1,967 |
| 1.0.5, 1.0.6 | 3,879 | 3,308 | 1,967 |
| 2.0.0-2.6.0 | 3,498 | 2,927 | 1,967 |
| 2.6.1 | 3,498 | 2,577 | 1,967 |
| 2.6.5 | 3,498 | 2,551 | 1,967 |
| 2.7.0 | 3,463 | 2,467 | 1,967 |
| 2.7.1 | 1,967 | none | the one step |

From 2.7.1, 3.0.0 changes 14 files (btd, ocbmd, the new `ocbm-wpa_supplicant`, `retired.list` and ten scripts) and
leaves 11 as 2.7.1 had them (carplayd, iap2d, iap_role_switch and eight scripts). `final_kb` stays 3,950: it describes a
final adapter, not a package, and it is under every reading above.

**What an older adapter does with the 3.0.0 package.** Every published updater, 1.0.1 to 2.7.1 (six distinct
`ocbm_update.sh`), checks FROM_MIN in the same place: after the package's sums, the product, chip, factory mode, install
mode, a pending update and "newer than installed", and before it counts a file. It refuses with one line in
`/etc/ocbm/update_result`, `refused <VERSION>: This package updates OCBM 2.7.1 or newer; the adapter runs <X>.`, which
`MGMT_INFO` reports (`"update":"refused"`). Nothing is placed and nothing restarts; the lock and the unpacked copy in
`/tmp` go. The same from Carlink over USB (no published version has the Wi-Fi link) and from a stick, where the package
is then renamed `.refused` and `OCBM_RESULT.txt` says REFUSED with that line. Checked offline on 1 Dec against a dry build
of the 3.0.0 package from `6993910`'s programs: each published version's own updater refuses it, and 2.7.1's, on the
published 2.7.1 files, places it (14 files, ~1,583 KB plus the 384 KB spare). `tools/ocbm_update_test.sh` runs the same
check against every published updater git has.

**From a stick: two passes.** Every published dispatcher takes one package per start, and with two on the stick it
refuses both, using neither ("There is more than one OCBM update package on the stick. Leave only the newest", which an
adapter on 2.7.0 or older cannot take yet). So: v2.7.1's package and its `.sha256` alone, start the adapter; once its
trial has committed (Carlink connected) and `OCBM_RESULT.txt` says UPDATED, 3.0.0's package and its `.sha256` alone,
start it again.

**Carlink's part (the app's job, not the adapter's).** It pins both packages: v2.7.1's (FROM_MIN 1.0.1, `need_kb` 3,349)
and v3.0.0's (FROM_MIN 2.7.1). An adapter on 2.7.1 or newer is offered 3.0.0, in one step. One on 2.7.0 or older
is offered 2.7.1 as "step 1 of 2", with its own confirm; step 2 is offered only after step 1 has committed
(`MGMT_INFO` `"update":"committed"`, installed 2.7.1), with a confirm of its own, and never starts unasked. Each step's
room is checked against the adapter's free flash as it is then.

**Bench packages** (the Mac's, never published): keep naming every published version older than the tree's (`--from`
each; FROM_MIN 1.0.1). A bench package must land on units that run bench builds, labelled with the last published
number, and an adapter refuses a package that leaves out a file it needs: "The package lacks /<file>, which this adapter
needs: it updates from OCBM 2.7.1, and the adapter runs 2.7.1." A package from 2.7.1 alone leaves out every file 3.0.0
has as 2.7.1 had it, so a bench unit refuses it whenever its build changed one of those (today carplayd, iap2d,
iap_role_switch, `ocbm_finish.sh`, `ocbm_restore.sh`, `ocbm_update.sh`, `phone_reset.sh`, `projection_up.sh`,
`radio_detect.sh`, `run_ocbmd.sh`, `run_supervisor.sh`); a unit on 3.0.0's own payload takes it as "no files
changed". `/tmp/bench_update_any_version` passes the version check only. The wide package's one cost is its build-time
`need_kb`, the 1.0.1 figure (3,917 at `6993910`), against `final_kb` 3,950: when it outgrows that, drop the 1.0.x
`--from` (2.0.0's figure, 3,498) rather than raise `final_kb`. Before a release package goes onto a bench unit, check it
against that unit's own tree offline.

The installer image (`tools/make_ocbm_installer.sh`) is unchanged and one step: on a stock adapter it installs, and on one
already on OCBM, in trial or final, `once.sh` (`image_update`) hands the image's own `ocbm_update.sh` the whole payload as
a package that updates from any version (FROM_MIN 0.0.0), needing the one-step room above.

### Component footprint

*(The pre-build estimate table that stood here is dropped: its three C rows described helpers that
were never written — every box daemon is Rust — and MEASURED figures follow below.)*

### Fitting the heavy case (stackable)

1. **Rust size profile** (above) — often 2–4× smaller than default release.
2. **UPX** — an *optional manual* shrink, NOT applied by the installer (**3.96**, run in the Lima `ccpa-build` VM; host
   UPX 5.x segfaults the box's 3.14 kernel, so `upx -t`-verify the packed output); ~50% further shrink.
   Measured: ocbmd 454,864 → 230,316 B. (`tools/upx_pack.sh`, the one-command form, left main with the
   hand-install tools in 1.0.5; it is at tag `v1.0.4`.)
3. **jffs2 auto-compression** — free on-media reduction.
4. **Run from `/tmp` (RAM)** — persist a small `.tar.xz` of binaries in rootfs, unpack to the 107 MB
   tmpfs at boot via a tiny loader; running binaries never touch flash.
5. **Lean custom `mtd2`** — reflash a rootfs that drops more vendor cruft.

### What the size plan got right, and what it did not

The original recommendation was "keep the low-level glue in C, write OCBM in Rust". **The C half was
not taken** — every box daemon is Rust — and the "hard measured number" it deferred was produced (see
the measured blocks above). What held: the Rust size profile, UPX packing, and the box's scope —
pairing + key-derivation + the RTSP relay, with no decode on the box.
