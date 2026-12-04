#!/usr/bin/env bash
# make_ocbm_update.sh — build the update package (ocbm-update-X.Y.Z.tgz) that takes an adapter already
# on a one-file OCBM install (trial or final) to this tree's OCBM over the app's OCBM link: Carlink
# pushes it to /tmp/ocbm-update.tgz and sends MGMT_UPDATE, and ccpa/installer/ocbm_update.sh installs
# it as a trial that falls back to the version it replaced.
#
#   tools/make_ocbm_update.sh --from SUMS [--from SUMS ...] [OUT_DIR]   # default ~/.cache/carlink-artifacts/ocbm_update
#
# One --from for every published version the package updates: the oldest it takes and each one after
# it. SUMS is that version's SHA256SUMS (an installer image's tmp/ocbm/SHA256SUMS, or its package's),
# with its VERSION file beside it. The package holds this version's sums for every payload file
# (SHA256SUMS), but only the files that differ from any of them (files/): builds of an unchanged source
# differ between toolchains (1.0.5 and 2.0.0 shipped an iap_role_switch that 1.0.1's sums don't name),
# and an adapter on any of these versions must find in files/ whatever it lacks. FROM_MIN names the
# oldest given; ocbm_update.sh refuses an older adapter rather than leave it half updated. The build
# refuses when a published version (a v* or installer-* tag here) from FROM_MIN up has no --from.
#
# A RELEASE package updates in two steps (the owner's decision, 1 Dec 2026): the 3.0.0 package names 2.7.1's
# published sums alone (--from 2.7.1), so FROM_MIN is 2.7.1 and ROOM's need_kb is what a 2.7.1 adapter needs. An
# adapter on 2.7.0 or older takes the published v2.7.1 package first, then 3.0.0's, each a trial of its own. Keeping
# 2.7.1 as FROM_MIN in releases after 3.0.0 (--from 2.7.1 and each published version after it) keeps it at two steps;
# moving it is the owner's call. A package whose FROM_MIN leaves published versions behind is their second step, so
# the build refuses one whose FROM_MIN is not published (they would have no first step), and one given sums that are
# not their release's own (the commit in the VERSION beside them must have the tag's tree): a bench build keeps the
# last published version's number, and an adapter on the release would lack whatever its sums let the package leave
# out. BENCH packages, which must land on units running bench builds, may name every published version older than
# the tree's. The recipe and the figures: docs/ops/00_BUILD_AND_DEPLOY.md, "Update packages". The installer image
# (tools/make_ocbm_installer.sh) is one step and takes no --from.
#
# Room: the files that change, at JFFS2's ~0.7 of their size, plus the 384 KB spare, must fit
# final_kb in ccpa/installer/update_budget, or the build fails: no adapter could take the package.
# Over trial_kb it says so, and writes trial=no in the package's ROOM file: Carlink then updates
# trial adapters by finishing their install first (Remove stock firmware), which frees the room.
#
# Build the box binaries first (build.sh), as for tools/make_ocbm_installer.sh, whose payload list
# this uses (--sources), and the supplicant (tools/build_wpa_supplicant.sh): a package without
# ocbm-wpa_supplicant is a bench build's alone, asked for by name, OCBM_BENCH_WITHOUT_SUPPLICANT=1, NEVER a release's
# (the release review's R3, 2 Dec 2026), and the build checks that the payload list it publishes names it. Test hooks
# (tools/ocbm_update_test.sh): BIN_DIR IRS_BIN INSTALLER_DIR BUDGET MAKE_INSTALLER (the payload list's script)
# PUBLISHED (the published versions, in place of the tags; X.Y.Z@COMMIT also names the commit X.Y.Z was released at).
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALLER_DIR="${INSTALLER_DIR:-$REPO/ccpa/installer}"
MAKE_INSTALLER="${MAKE_INSTALLER:-$REPO/tools/make_ocbm_installer.sh}"
BUDGET="${BUDGET:-$INSTALLER_DIR/update_budget}"
RESERVE_KB=384
export INSTALLER_DIR

die() { printf 'make_ocbm_update: %s\n' "$*" >&2; exit 1; }
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
kb_on_flash() { local s; s=$(du -k "$1" | cut -f1); echo $(( (s * 7 + 9) / 10 )); }   # as ocbm_update.sh counts
vkey() { echo "$1" | awk -F. '{printf "%05d%05d%05d\n", $1, $2, $3}'; }   # X.Y.Z, comparable as text
older() { [ "$(vkey "$1")" \< "$(vkey "$2")" ]; }
ver_of() { head -1 "$(dirname "$1")/VERSION" 2>/dev/null | awk '{print $1}'; }
rev_of() { head -1 "$(dirname "$1")/VERSION" 2>/dev/null | awk '{print $3}'; }   # "2.7.1 ocbm 7012dcf": the build's commit
tree_of() { [ -n "$1" ] && git -C "$REPO" rev-parse -q --verify "$1^{tree}" 2>/dev/null; }
release_ref() {  # $1 a published version: the commit it was released at (its tag; with PUBLISHED, the @COMMIT after it)
  local e
  if [ -n "${PUBLISHED+set}" ]; then
    for e in $PUBLISHED; do case "$e" in "$1@"?*) echo "${e#*@}"; return 0 ;; esac; done
    return 1
  fi
  for e in "v$1" "installer-$1"; do
    git -C "$REPO" rev-parse -q --verify "refs/tags/$e" >/dev/null 2>&1 && { echo "refs/tags/$e"; return 0; }
  done
  return 1
}

froms=()
OUT="$HOME/.cache/carlink-artifacts/ocbm_update"
while [ $# -gt 0 ]; do
  case "$1" in
    --from) froms+=("${2:-}"); shift 2 ;;
    -*) die "unknown option $1" ;;
    *) OUT="$1"; shift ;;
  esac
done
[ "${#froms[@]}" -gt 0 ] \
  || die "usage: make_ocbm_update.sh --from SUMS [--from SUMS ...] [OUT_DIR] (SUMS: the SHA256SUMS of each version it updates from)"
ver=$(head -1 "$INSTALLER_DIR/VERSION" 2>/dev/null)
[ -n "$ver" ] || die "no $INSTALLER_DIR/VERSION"
from_vers=" "
from_ver=""
for f in "${froms[@]}"; do
  [ -s "$f" ] || die "no SHA256SUMS at '$f'"
  v=$(ver_of "$f")
  [ -n "$v" ] || die "no VERSION beside $f: it names the version those sums are"
  case "$from_vers" in *" $v "*) die "two --from for OCBM $v" ;; esac
  older "$v" "$ver" || die "this tree is OCBM $ver, not newer than $v, a version it would update from: bump $INSTALLER_DIR/VERSION"
  from_vers="$from_vers$v "
  if [ -z "$from_ver" ] || older "$v" "$from_ver"; then from_ver=$v; fi
done
if [ -n "${PUBLISHED+set}" ]; then
  published=$(for e in $PUBLISHED; do echo "${e%%@*}"; done)
else
  published=$(git -C "$REPO" tag -l 'v[0-9]*' 'installer-[0-9]*' 2>/dev/null | sed 's/^v//; s/^installer-//' | sort -u)
  [ -n "$published" ] || die "no release tags in this checkout (git fetch --tags): they name the published versions"
fi
lacking=""
behind=""
for p in $published; do
  if older "$p" "$from_ver"; then behind="$behind $p"; continue; fi
  older "$p" "$ver" || continue
  case "$from_vers" in *" $p "*) ;; *) lacking="$lacking $p" ;; esac
done
[ -z "$lacking" ] \
  || die "no --from for published OCBM$lacking: an adapter on it could lack a file the package leaves out (--from each version from $from_ver up)"
# Two steps (above): an adapter on a published version older than FROM_MIN updates to FROM_MIN first, with that
# release's own package, and then takes this one.
steps=""
if [ -n "$behind" ]; then
  case " $(echo $published) " in
    *" $from_ver "*) ;;
    *) die "FROM_MIN $from_ver is not a published version, and published OCBM$behind is older: an adapter on one would have no package to take first (--from the published sums of the version they update to first)" ;;
  esac
  for f in "${froms[@]}"; do
    v=$(ver_of "$f")
    r=$(release_ref "$v") || continue
    want=$(tree_of "$r") || die "no commit $r in this checkout: it is the one OCBM $v was released at (git fetch --tags)"
    [ "$(tree_of "$(rev_of "$f")")" = "$want" ] \
      || die "the sums given for OCBM $v ($f) are of build '$(rev_of "$f")', not of its release: an adapter on $v would lack whatever they let this package leave out. Give the release's own (its installer image's tmp/ocbm/SHA256SUMS, or its package's, with the VERSION beside them)"
  done
  steps="; adapters on older OCBM update to $from_ver first"
fi
final_kb=$(sed -n 's/^final_kb=//p' "$BUDGET" 2>/dev/null)
trial_kb=$(sed -n 's/^trial_kb=//p' "$BUDGET" 2>/dev/null)
[ -n "$final_kb" ] && [ -n "$trial_kb" ] || die "no final_kb and trial_kb in $BUDGET"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/all" "$stage/pkg/files"
sources="$("$MAKE_INSTALLER" --sources)" || die "tools/make_ocbm_installer.sh --sources failed"
missing=""
while IFS='|' read -r src dst; do
  [ -s "$src" ] || { missing="$missing $src"; continue; }
  mkdir -p "$stage/all/$(dirname "$dst")"
  cp "$src" "$stage/all/$dst" && chmod 755 "$stage/all/$dst"
done <<< "$sources"
[ -z "$missing" ] || die "missing inputs:$missing (box binaries: run build.sh; the supplicant: tools/build_wpa_supplicant.sh, or for a bench build without it OCBM_BENCH_WITHOUT_SUPPLICANT=1)"

( cd "$stage/all" && find . -type f | sed 's|^\./||' | LC_ALL=C sort | while read -r f; do sha "$f"; done ) \
  | awk '{print $1 "  " $2}' > "$stage/pkg/SHA256SUMS"
# The station program in the payload list this package publishes, whatever the list's script said (R3, above).
if [ "${OCBM_BENCH_WITHOUT_SUPPLICANT:-}" = 1 ]; then
  echo "make_ocbm_update: OCBM_BENCH_WITHOUT_SUPPLICANT=1: NO ocbm-wpa_supplicant in this package. A bench build only, NEVER a release: the hotspot mode cannot join a hotspot from it" >&2
else
  grep -q '  usr/sbin/ocbm-wpa_supplicant$' "$stage/pkg/SHA256SUMS" \
    || die "the payload list has no usr/sbin/ocbm-wpa_supplicant (tools/make_ocbm_installer.sh --sources): every release carries it; a bench build without it only by name, OCBM_BENCH_WITHOUT_SUPPLICANT=1"
fi
changed=0
need_kb=$RESERVE_KB
while read -r sum rel; do
  differs=""
  for f in "${froms[@]}"; do
    [ "$(awk -v r="$rel" '$2 == r {print $1}' "$f")" = "$sum" ] || differs="$differs $(ver_of "$f")"
  done
  [ -n "$differs" ] || continue
  mkdir -p "$stage/pkg/files/$(dirname "$rel")"
  cp -p "$stage/all/$rel" "$stage/pkg/files/$rel"
  need_kb=$((need_kb + $(kb_on_flash "$stage/all/$rel")))
  changed=$((changed + 1))
  echo "  changed: $rel (differs from$differs)"
done < "$stage/pkg/SHA256SUMS"

rev="$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)"
git -C "$REPO" diff --quiet HEAD 2>/dev/null || rev="$rev-dirty"
echo "$ver ocbm $rev" > "$stage/pkg/VERSION"
echo "$from_ver" > "$stage/pkg/FROM_MIN"

[ "$need_kb" -le "$final_kb" ] \
  || die "the package needs about $need_kb KB of flash ($changed files plus $RESERVE_KB KB spare), more than a final adapter has ($final_kb KB, $BUDGET): no adapter could take it"
trial=yes
if [ "$need_kb" -gt "$trial_kb" ]; then
  trial=no
  echo "make_ocbm_update: about $need_kb KB is more than a trial adapter has ($trial_kb KB): Carlink updates trial adapters by finishing their install first (Remove stock firmware)" >&2
fi
printf 'need_kb=%s\ntrial=%s\n' "$need_kb" "$trial" > "$stage/pkg/ROOM"

mkdir -p "$OUT"
pkg="$OUT/ocbm-update-$ver.tgz"
# Plain ustar, root-owned, and nothing but the package: the Mac's tar adds a ._ entry beside every file
# with extended attributes unless told not to (b93e050), and the adapter would unpack each one.
if tar --version 2>/dev/null | grep -q bsdtar; then
  tflags=(--format ustar --uid 0 --gid 0 --uname root --gname root --no-mac-metadata --no-xattrs)
else
  tflags=(--format=ustar --owner=root:0 --group=root:0 --sort=name)
fi
( cd "$stage/pkg" && COPYFILE_DISABLE=1 tar "${tflags[@]}" -cf - VERSION FROM_MIN SHA256SUMS ROOM files ) | gzip -n -9 > "$pkg"
stray=$(gzip -dc "$pkg" | tar -tf - | grep -Ev '^(VERSION|FROM_MIN|SHA256SUMS|ROOM|files/.*)$' || true)
stray="$stray$(gzip -dc "$pkg" | tar -tf - | grep -E '(^|/)\._' || true)"
[ -z "$stray" ] || { rm -f "$pkg"; die "the package holds entries it should not:"$'\n'"$stray"; }
( cd "$OUT" && sha "$(basename "$pkg")" > "$(basename "$pkg").sha256" )
printf 'make_ocbm_update: %s (from %s; checked against%s%s): %s files changed, about %s KB on flash, trial=%s\n  %s\n  %s\n' \
  "$ver ocbm $rev" "$from_ver" "${from_vers% }" "$steps" "$changed" "$need_kb" "$trial" "$pkg" "$(cut -d' ' -f1 "$pkg.sha256")"
