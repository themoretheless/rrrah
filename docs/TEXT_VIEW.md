# Plain-text viewing

Status: implemented 2026-12-09 for the viewer, CLI inspection and mixed-folder
navigation. Text is not an image container, so it is admitted only after every
known format magic has failed and `image::guess_format` found nothing. A file
whose extension already names an image, RAW or vector container keeps its typed
decoder: text content in `photo.jpg`, a truncated `.xbm` or a PostScript `.ai`
stays a decoder error instead of silently becoming a text page. Text extensions
and unknown or extension-less names are routed by content.

## Pipeline

```text
Path -> classify -> bounded source -> encoding check -> paginate -> SVG page
     -> resvg/tiny-skia (system monospace font) -> DecodedRaster -> raster viewer
```

The decoder lives in `crates/rrrah-decode/src/text.rs`. Pages are ordinary
`DecodedRaster` values, so the existing raster cache, zoom/fit controls, page
navigation (`[`/`]`) and SDR color preparation apply unchanged. `image_index`
selects the page and participates in the raster cache key, so pages never share
an entry.

## Encoding policy

| Input | Result |
|---|---|
| UTF-8 (no BOM) | accepted |
| UTF-8 with `EF BB BF` | BOM stripped, accepted |
| UTF-16LE with `FF FE` | accepted |
| UTF-16BE with `FE FF` | accepted |
| `FF FE 00 00` (UTF-32LE) | refused |
| Any other byte sequence | `InvalidText`: not UTF-8, and legacy single-byte encodings are refused |
| Empty file | not text (stays "unsupported") |

The encoding is never guessed. A Windows-1251 or Latin-1 document is refused
with an explicit error instead of being rendered as mojibake, because a wrong
guess silently changes the document. Adding a legacy encoding later requires an
explicit user choice (the pattern used by `--rla-alpha`/`--untagged-color`), not
a heuristic.

## Bounds

| Limit | Value |
|---|---|
| Source bytes | 32 MiB, larger keeps `InputTooLarge` |
| Control-character share | below 1% (UTF-8 and decoded UTF-16) |
| NUL bytes | rejected for non-UTF-16 input |
| Lines per page | 64 |
| Display columns per page | 120 (East Asian wide glyphs count 2, combining marks 0) |
| Page size | 1064 × 1184 px RGBA8 (≈5 MiB, inside the 512 MiB raster cap) |
| Pages | `ceil(lines / 64)`; out-of-range `image_index` is a typed `UnsupportedImageIndex` |

`--inspect` reports the rendered page raster (1064 × 1184) together with the page
index and count; it does not report source-level line, column or encoding
metadata yet. Pages beyond the first are selected with `--image-index N` or, in
the viewer, `[`/`]`.

Wrapping is display-only: the decoded text keeps every character, tabs expand to
the next 4-column stop, C0 controls (except tabs and line endings) display as
`·`, and CRLF/CR normalize to LF. Rendering uses `xml:space="preserve"` and
escapes `&`, `<`, `>`; the page is black text on white.

## Security posture

- Bounded read and cancellation checks before decoding, every 4096 source lines
  and before rendering.
- No embedded images, scripts, external SVG references or fonts from the source
  file: the generated SVG contains only a background rectangle and `<text>`.
- System fonts are the same snapshot identity already used by SVG text
  rendering (`rrrah_decode::svg_font_resource_identity`); the text decoder adds
  no new font source.
- Pagination counts all wrapped rows but keeps only the requested 64 rows.
  The source and normalized text still occupy memory. Combining marks can
  increase row byte length without consuming display columns.

## Tests

`crates/rrrah-decode/src/text.rs` covers UTF-8/UTF-16/BOM acceptance, CRLF
normalization, legacy-encoding and binary refusal, pagination and typed
out-of-range pages, page boundaries across wraps and empty rows, tab expansion, wide/combining glyph column accounting, SVG
escaping, cancellation, and the public `decode_image` entrypoint routing a
`.txt` file to the text page. The glyph-ink test is `#[ignore]`d because it
depends on a system monospace font. Viewer-side tests cover discovery
(`gallery::scan_folder`), drop inspection and neighbour navigation for text
candidates.

## Not implemented

- Editing, search, word wrap by words (wrapping is by display columns), syntax
  highlighting, line numbers, horizontal scrolling of unwrapped long lines, and
  virtualized scrolling beyond page-sized rasters.
- Legacy single-byte encodings (Windows-1251, KOI8-R, Latin-1).
- Binary detection beyond the control-character/NUL heuristics; a binary file
  made of printable ASCII bytes is displayed as text.
