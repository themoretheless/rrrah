#!/bin/sh
# Offscreen QA for the rrrah-manager duplicate-review screenshot path.
#
# The demo catalogs under .tools/demo*/catalog.sqlite predate the Lin catalog
# rewrite and cannot be opened by the current Catalog::open, so this script
# builds fresh catalogs from the demo manifests with the current CLI
# (read-only import: --library-exported --no-embed --no-metadata). It then
# verifies, without opening a window and without touching any library file or
# the OS Trash:
#   * --duplicates --screenshot on the 12-asset / 4-group catalog (split screen);
#   * the same catalog at the minimum 900x620 window size;
#   * --duplicates --screenshot on a 0-group catalog (empty state);
#   * stdout JSON reports the right duplicate-group count and asset count;
#   * --duplicates conflicts with --edit (clap rejects the combination);
#   * no file under the demo libraries or manifests was modified.
#
# Usage: scripts/qa_duplicates.sh [OUT_DIR]
# Environment:
#   RRRAH_DEMO_ROOT  directory containing demo/ and demo2/ (default: <repo>/../.tools)
#   RRRAH_BIN        rrrah binary (default: <repo>/target/debug/rrrah)
#   RRRAH_MANAGER    rrrah-manager binary (default: <repo>/target/debug/rrrah-manager)
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUT=${1:-"${TMPDIR:-/tmp}/rrrah-qa-duplicates"}
DEMOS=${RRRAH_DEMO_ROOT:-"$ROOT/../.tools"}
RRRAH=${RRRAH_BIN:-"$ROOT/target/debug/rrrah"}
MANAGER=${RRRAH_MANAGER:-"$ROOT/target/debug/rrrah-manager"}

fail() {
  echo "qa_duplicates: FAIL: $*" >&2
  exit 1
}

[ "$OUT" != "/" ] || fail "refusing to use / as the output directory"
[ -x "$RRRAH" ] || fail "missing $RRRAH (run: cargo build -p rrrah --offline)"
[ -x "$MANAGER" ] || fail "missing $MANAGER (run: cargo build -p rrrah-manager --offline)"
[ -f "$DEMOS/demo2/manifest.json" ] || fail "missing $DEMOS/demo2/manifest.json (set RRRAH_DEMO_ROOT)"
[ -d "$DEMOS/demo2/library" ] || fail "missing $DEMOS/demo2/library"
[ -f "$DEMOS/demo/manifest.json" ] || fail "missing $DEMOS/demo/manifest.json"
[ -d "$DEMOS/demo/library" ] || fail "missing $DEMOS/demo/library"

DEMOS=$(CDPATH= cd -- "$DEMOS" && pwd)
mkdir -p "$OUT"
OUT=$(CDPATH= cd -- "$OUT" && pwd)

marker="$OUT/.marker"
rm -f "$marker"
touch "$marker"

png_size() {
  file "$1" | sed -n 's/.*PNG image data, \([0-9][0-9]*\) x \([0-9][0-9]*\).*/\1x\2/p'
}

# 1. Fresh catalogs from the demo manifests (no metadata is written into the
#    libraries, and the stale SQLite catalog files are never opened).
rm -rf "$OUT/catalogs"
mkdir -p "$OUT/catalogs/dups" "$OUT/catalogs/unique"
dups_catalog="$OUT/catalogs/dups/catalog.sqlite"
unique_catalog="$OUT/catalogs/unique/catalog.sqlite"
"$RRRAH" --catalog "$dups_catalog" --import-apple "$DEMOS/demo2/manifest.json" \
  --library "$DEMOS/demo2/library" --library-exported --no-embed --no-metadata \
  >"$OUT/import-dups.json"
"$RRRAH" --catalog "$unique_catalog" --import-apple "$DEMOS/demo/manifest.json" \
  --library "$DEMOS/demo/library" --library-exported --no-embed --no-metadata \
  >"$OUT/import-unique.json"
grep -q '"applied_assets": 12' "$OUT/import-dups.json" || fail "demo2 import did not apply 12 assets"
grep -q '"failure_count": 0' "$OUT/import-dups.json" || fail "demo2 import reported failures"
grep -q '"applied_assets": 3' "$OUT/import-unique.json" || fail "demo import did not apply 3 assets"

# 2. Split-screen review on the 4-group catalog (1600x1000).
review="$OUT/duplicates-review.png"
json=$("$MANAGER" --catalog "$dups_catalog" --duplicates \
  --screenshot "$review" --width 1600 --height 1000)
echo "review: $json"
[ -s "$review" ] || fail "screenshot was not written: $review"
[ "$(png_size "$review")" = "1600x1000" ] || fail "unexpected review PNG size: $(png_size "$review")"
case "$json" in
  *'"assets":12'*'"thumbnails":2'*'"duplicates":4'*) ;;
  *) fail "expected assets 12, thumbnails 2, duplicates 4 in review JSON: $json" ;;
esac

# 3. The same catalog at the minimum window size (900x620).
small="$OUT/duplicates-review-900x620.png"
json=$("$MANAGER" --catalog "$dups_catalog" --duplicates \
  --screenshot "$small" --width 900 --height 620)
echo "small:  $json"
[ "$(png_size "$small")" = "900x620" ] || fail "unexpected 900x620 PNG size: $(png_size "$small")"

# 4. Empty state on a catalog without exact duplicate groups.
empty="$OUT/duplicates-empty.png"
json=$("$MANAGER" --catalog "$unique_catalog" --duplicates \
  --screenshot "$empty" --width 900 --height 620)
echo "empty:  $json"
[ -s "$empty" ] || fail "empty-state screenshot was not written: $empty"
[ "$(png_size "$empty")" = "900x620" ] || fail "unexpected empty PNG size: $(png_size "$empty")"
case "$json" in
  *'"assets":3'*'"duplicates":0'*) ;;
  *) fail "expected assets 3, duplicates 0 in empty-state JSON: $json" ;;
esac

# 5. --edit and --duplicates are mutually exclusive.
if "$MANAGER" --catalog "$dups_catalog" --duplicates --edit \
  >"$OUT/conflict.out" 2>"$OUT/conflict.err"; then
  fail "--duplicates --edit was accepted"
fi
grep -q "cannot be used with" "$OUT/conflict.err" \
  || fail "clap conflict message missing: $(cat "$OUT/conflict.err")"

# 6. The imports and renders must not modify library files or manifests.
touched=$(find "$DEMOS/demo2/library" "$DEMOS/demo/library" \
  "$DEMOS/demo2/manifest.json" "$DEMOS/demo/manifest.json" \
  -newer "$marker" -print)
[ -z "$touched" ] || fail "QA modified demo files: $touched"

echo "qa_duplicates: OK (review=$review, empty=$empty)"
