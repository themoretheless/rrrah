# osxphotos → JSON metadata: field inventory for a Rust importer

Evidence baseline: **osxphotos 0.78.3 installed** at `.tools/venv-osxphotos` (site-packages path used below), Python 3.14.11, macOS 27.3.0 arm64.
All quotes below are from the *installed* package (ground truth) or official docs. `SP` = `.tools/venv-osxphotos/lib/python3.14/site-packages`.

## 0. Environment / version (Q6)

```
$ .tools/venv-osxphotos/bin/osxphotos --version
osxphotos, version 0.78.3
Python 3.14.11 ... macOS 27.3.0, arm64
```
`SP/osxphotos-0.78.3.dist-info/METADATA`: `Requires-Python: >=3.10`; deps `Click>=8.1.3,<9.0`, `Mako`, `rich`, `rich_theme_manager`. Version constant: `SP/osxphotos/_version.py`.

**CLI gotcha (sandbox only):** the CLI creates `~/.config/osxphotos`, `~/.local/share/osxphotos` at import time (`cli/common.py:113`, `get_config_dir()`). Under a restricted process it dies with `PermissionError: ... '/Users/.../.config/osxphotos'`. Workaround used here: `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME` to a writable dir. Not a product bug.

## 1. The command that yields JSON (Q1)

`query` has `--json` but **no file argument and no `--limit`**. Help text: `--json  Print output in JSON format.`
README (`README.md`, line 320) shows the intended usage — shell redirect:

```
osxphotos query --keyword Kids --json --library ~/Pictures/Photos\ Library.photoslibrary >results.json
```

Implementation (`SP/osxphotos/cli/print_photo_info.py:12`):
```python
dump.extend(p.json(shallow=False) for p in photos)
print_func(f"[{', '.join(dump)}]")
```
So the top level is a **JSON array** of full (`shallow=False`) `PhotoInfo` dicts — not one object, not a dict keyed by uuid. Non-shallow matters: it adds `rating`, `burst_key`, `date_original`, `tzname`, `ai_caption`, `person_info`, `album_info`, etc. (see §2). Key order is sorted (`photoinfo.py: json()` → `json.dumps(..., sort_keys=True)`), output is compact (one photo per line, `indent=None`). Datetimes serialize via `o.isoformat()`; lists of strings (keywords, albums, persons, labels) are **sorted**; `location` is deliberately not sorted.

Sample-a-few knobs that actually exist: `--uuid UUID` (repeatable), `--uuid-from-file`, `--count`, `--library`. `--limit` exists only on **export** (`SP/osxphotos/cli/export.py:200`: *"Export at most LIMIT photos. Useful for testing."*). `dump --json` still works but is deprecated (*"NOTE: dump is DEPRECATED ... Use 'osxphotos query' instead."*).

## 2. Field table (Q2)

`asdict()` source: `SP/osxphotos/photoinfo.py:2160` (`asdict`), `:2176` (`_asdict_uncached`). Shallow keys = always present; "non-shallow" = present in `query --json` output too (since it calls `json(shallow=False)`).

| Need | JSON key | Type / example | Confirmed from |
|---|---|---|---|
| capture date | `date` | ISO8601 str, tz-aware: `"2023-05-01T12:34:56+02:00"` | `photoinfo.py:144` `"""Asset creation date as timezone aware datetime object"""`; `:2200` |
| tz offset | `tzoffset` | int, **seconds** (`7200`) | `photoinfo.py:181` `"""Timezone offset from UTC in seconds for the Photo creation date"""` |
| tz name | `tzname` | str or null (Photos<5 → null) — *non-shallow* | `photoinfo.py:186`; `:2290` region |
| original EXIF date | `date_original` | ISO8601 — *non-shallow* | `photoinfo.py:149` |
| modified/added/trashed | `date_modified`, `date_added`, `date_trashed` | ISO8601 or null | `:2197-2199` |
| GPS numeric | `latitude`, `longitude` | float or null (from EXIF) | `:2224`,`:2229` |
| GPS tuple | `location` | `[lat, lon]` tuple→array, or null | `:2228`; `json()` skips sorting for `location` |
| place name | `place.name` | str or null | `placeinfo.py:363`, `:565` |
| place address text | `place.address_str` | str or null | `placeinfo.py:349` |
| structured address | `place.address` | dict/absent: see below | `placeinfo.py` `PostalAddress` namedtuple |
| country code | `place.country_code` | 2-letter str (`"GB"`) | `placeinfo.py:353` |
| at home | `place.ishome` | bool | `placeinfo.py` |
| detailed names | `place.names` | dict with `country`, `state_province`, `sub_administrative_area`, `city`, `additional_city_info`, `ocean`, `inland_water`, `area_of_interest`, `region`, `sub_throughfare`, `postal_code`, `street_address`, `body_of_water`, `field0/5/10/13/15/16` (empty lists when unset) | `placeinfo.py:52-72` (`PlaceNames`) |
| albums | `albums` | `["Album A", ...]` (names, sorted) | `photoinfo.py:2192`; `json()` sorts |
| folders | `folders` | **dict** `{album_title: [folder_names]}` | `:2182` `folders = {album.title: album.folder_names for album in self.album_info}`; `:2208` |
| album objects | `album_info` | list of dicts: `uuid, creation_date, start_date, end_date, owner, title, folder_names, folder_list, sort_order, parent` — *non-shallow* | `albuminfo.py:135`, `:289` |
| folder_album? | — | **no such key**; folder↔album link is `folders` / `album_info[].folder_names` | absent from both key lists |
| keywords | `keywords` | `["kid", ...]` list[str] | `:2225` |
| persons (names) | `persons` | `["Alice", ...]` list[str] | `:2244` |
| persons (detail) | `person_info` | list[dict]: `uuid, name, displayname, keyface, facecount, keyphoto, favorite` — *non-shallow* | `personinfo.py:112` |
| ML labels | `labels` | list[str], Photos 5+ only, else `[]` | `photoinfo.py:1696` `"""returns list of labels applied to photo by Photos image categorization"""` |
| labels normalized | `labels_normalized` | list[str] — *non-shallow* | `:2273` |
| favorite | `favorite` | bool | `photoinfo.py:822` `"""True if picture is marked as favorite"""` |
| hidden | `hidden` | bool | `photoinfo.py:837` `return self._info["hidden"] == 1` |
| visible | `visible` | bool (inverse-ish of hidden, includes trashed nuance) | `:840` |
| rating | `rating` | int 0–5, **always 0 on Photos** (iPhoto only) — *non-shallow* | `photoinfo.py:832` `"""Star rating ... for Photos, always returns 0"""` |
| id | `uuid` | str, uppercase UUID | `:2259` |
| filenames | `original_filename`, `filename` | str; `filename` = on-disk name (Photos 5 mangles it) | `:2230`,`:2206`; `:129` `"""original filename ... Photos 5 mangles filenames upon import"""` |
| photo/movie | `isphoto`, `ismovie` | bool | `photoinfo.py:961/956` |
| RAW pair | `has_raw` | bool, "RAW+JPEG pair" | `photoinfo.py:1408` `"""returns True if photo has an associated raw image (that is, it's a RAW+JPEG pair)"""` |
| is raw asset | `israw` | bool (uti contains `raw-image`) | `photoinfo.py:1413` |
| RAW is original | `raw_original` | bool ("Use RAW as Original") | `photoinfo.py:1418` |
| RAW path | `path_raw` | str or null; `uti_raw` companion | `:2236`,`:2256` |
| burst | `burst` | bool | `photoinfo.py:992` |
| burst key photo | `burst_key` | **bool** ("is key image"), not an id — *non-shallow* | `photoinfo.py:1007` `"""Returns True if photo is a burst photo and is the key image for the burst set"""` |
| burst siblings | `burst_photos` | list[str] **of UUIDs** (self excluded) — *non-shallow* | `:2255` `dict_data["burst_photos"] = [p.uuid for p in self.burst_photos]`; `photoinfo.py:1039` |
| live photo | `live_photo` | **bool** — no `is_live` key exists | `photoinfo.py:1054` `"""Returns True if photo is a live photo"""` |
| live photo video | `path_live_photo`, `path_edited_live_photo` | str or null | `:2235`,`:2232` |
| exif | `exif_info` | object/dict, keys **exactly**: `flash_fired, iso, metering_mode, sample_rate, track_format, white_balance, aperture, bit_rate, duration, exposure_bias, focal_length, fps, latitude, longitude, shutter_speed, camera_make, camera_model, codec, lens_model, date, tzoffset, tzname` | `exifinfo.py:15-39` (dataclass); `photoinfo.py:2180` `dataclasses.asdict(self.exif_info) ... else {}` |
| dimensions | `height`, `width` | int, *current* version; `original_height`, `original_width` too | `photoinfo.py:1433/1438`, `:2212` |
| UTI | `uti`, `uti_original`, `uti_edited`, `uti_raw` | str (`"public.jpeg"`) | `:2257-2259` |
| extension | **none** | no `ext` property/key on PhotoInfo; derive from `original_filename`/`path` or `{ext}` template | `dir(PhotoInfo)` → no `ext`; absent from key list |
| misc but useful | `ismissing`, `incloud`, `iscloudasset`, `intrash`, `hasadjustments`, `hdr`, `panorama`, `portrait`, `screenshot`, `selfie`, `slow_mo`, `time_lapse`, `shared`, `external_edit`, `description`, `title`, `path`, `path_edited`, `fingerprint`, `original_filesize`, `orientation`, `library`, `comments`, `likes`, `score`, `adjustment_type`, `imported_by`, `ai_caption`, `spatial` | see source | `photoinfo.py:2191-2311` |

`place.address` fields (from `PostalAddress` namedtuple, `placeinfo.py:30`): `street, sub_locality, city, sub_administrative_area, state_province, postal_code, country, iso_country_code`. Earlier Photos versions return a null-filled `CNPostalAddress`/`PlaceInfo4`, and `PlaceInfo4.asdict()` is only `{name, names, country_code}` — so treat `address`/`address_str` as optional (`placeinfo.py:466`, `:565`).
`score` = `ScoreInfo` floats (`overall, curation, promotion, highlight_visibility, behavioral, failure, harmonious_color, immersiveness, interaction, interesting_subject, intrusive_object_presence, lively_color, low_light, ...`), `scoreinfo.py:11`; empty `{}` when `self.score` is falsy.

## 3. "Not downloaded from iCloud" (Q3)

* `ismissing` — `photoinfo.py:734`: `"""returns true if photo is missing from disk (which means it's not been downloaded from iCloud)"""`, `return self._info["isMissing"] == 1`. Same docstring warns the WAL means a *recently* downloaded photo may still report `isMissing = 1` until the DB is re-synced.
* `incloud` — `True` = cloud asset and synced; `False` = cloud asset not yet synced; `None` = not a cloud asset (`photoinfo.py:966`).
* `iscloudasset` — `photoinfo.py:974` (`cloudAssetGUID is not None`).
* `path`/`path_live_photo` are `None` for missing originals (`path_live_photo` docstring: *"If photo is missing, returns None"*).
* `--download-missing` is an **export** flag only, and it drives **Photos.app via AppleScript** (export help): *"Attempt to download missing photos from iCloud. The current implementation uses Applescript to interact with Photos to export the photo which will force Photos to download from iCloud if the photo does not exist on disk. ... only works if the Photos library is synched to iCloud. Note: --download-missing does not currently export all burst images; only the primary photo will be exported"*. Companion flag `--use-photokit` (*"Use with '--download-missing'"*) switches to a faster Photokit/Photos-scripting path.
* Practical consequence for the Rust importer: `query --json` can list everything offline (DB only), but bytes for missing assets need Photos.app running + Automation permission + iCloud. `download_missing` also implies per-photo AppleScript round-trips and is unavailable for "copy-only" exporters.

## 4. export + exportdb + JSON manifest (Q4)

* `osxphotos export DEST` writes `DEST/.osxphotos_export.db` by default; `--exportdb EXPORTDB_FILE` overrides (*"Specify alternate path for database file which stores state information for export and --update"*). It is a **SQLite state store** (tables `version, about, files, runs, info, exifdata, edited, converted, sidecar, detected_text, export_data, history, ...` — `SP/osxphotos/export_db.py:866-1140`), for `--update` de-duplication, **not** a metadata manifest. `osxphotos exportdb <db>` inspects it (`--version`, `--runs`, `--last-run`, `--check-signatures`, `--vacuum`).
* **JSON manifest of an export** = `--report FILE.json` (extension picks the format; `.csv`, `.json`, `.db`, `.sqlite` supported). Record fields (`cli/report_writer.py:379-433`): `datetime, filename, exported, new, updated, skipped, exif_updated, touched, converted_to_jpeg, sidecar_xmp, sidecar_json, sidecar_exiftool, missing, error, exiftool_warning, exiftool_error, extended_attributes_written, extended_attributes_skipped, cleanup_deleted_file, cleanup_deleted_directory, exported_album, sidecar_user, user_written, user_skipped, user_error, aae_written, aae_skipped, uuid` (booleans are real `true/false` in JSON; CSV drops `uuid` — *"uuid not yet supported in CSV report"*, `:127`). This is one flat array of *files*, **not** PhotoInfo metadata.
* Per-photo metadata sidecars: `--sidecar json` / `--sidecar exiftool` write `photoname.ext.json` — these are **exiftool-shaped** tag dumps, not `PhotoInfo.asdict()` (help text; `photoexporter.py` imports `exiftool_json_sidecar`).
* For an importer, `query --json > all.json` remains the single-shot full-metadata source; `export --report x.json` is only a reconciliation log of files.

## 5. TCC / Full Disk Access (Q5)

The real library **is present** at `~/Pictures/Photos Library.photoslibrary`, and `osxphotos` **could not read it**:

```
$ osxphotos query --json --library "/Users/themoretheless/Pictures/Photos Library.photoslibrary"
Processing database .../database/Photos.sqlite
photos.db locked, creating temporary copy.
WARNING - photosdb.py - 435 - Error getting database version from ...: Error copying ... Photos.sqlite to /var/folders/.../Photos.sqlite
Something went wrong and osxphotos encountered an error:
Error copying ... Photos.sqlite to .../Photos.sqlite
Crash log written to '.../osxphotos_crash.log'
```

Underlying exception (`osxphotos_crash.log`, `photosdb.py:783` → `fileutil.py:780`):
`OSError: Error copying ... Photos.sqlite to ...: [Errno 1] Operation not permitted: '/Users/themoretheless/Pictures/Photos Library.photoslibrary/database/Photos.sqlite'`
Also `ls` on the library itself returns `Operation not permitted`. So: **no real JSON sample was obtainable** — TCC blocks the DB even from a temp copy, and I did not attempt to bypass it. A plain `Exception`/`OSError` (errno 1), plus a crash log written to CWD, is the failure signature to mirror in the Rust importer (map to "no Full Disk Access" and prompt the user).

Note: Full Disk Access is **not documented** in the official docs I checked — greps for `Full Disk Access`/`TCC`/`Operation not permitted` over `README.md`, `API_README.md`, `https://rhettbull.github.io/osxphotos/cli.html` and `.../index.html` returned **zero hits**; the requirement is empirical (and confirmed by the run above). Only in-code hint: `photokit.py:73-75` mentions removing and re-adding Full Disk Access when Photos automation permission was reset.

## 6. Not confirmed / must verify on a real library

1. **Actual JSON payload** — blocked by TCC (above). Every key above is from source, not from observed output.
2. `exif_info` inner keys: dataclass is authoritative for *names*, but `date`/`tzoffset`/`tzname` come from `ZDATECREATED`/`ZTIMEZONEOFFSET`/`ZTIMEZONENAME`, *"added in Ventura / Photos 8 so may not be present"* (`exifinfo.py:67`) → `null` on older libraries. All fields are `Optional`.
3. `exif_info` carries **no** `date_time_original` tag name — it is `exif_info.date`. Do not look for the EXIF tag name in JSON.
4. `place` is `{}` when there is no reverse-geocoded location, and `PlaceInfo4` (Photos ≤4) yields only `{name, names, country_code}` — the Rust struct must treat every `place.*` field as optional regardless of library version.
5. `rating` is always 0 for Photos libraries (iPhoto-only) — do not build UI on it.
6. `labels` / `labels_normalized` empty on Photos ≤4; `persons` empty until face detection has run.
7. `folders` values are folder **name** lists, not ids (ids only in `album_info[].folder_list`); duplicate album titles across folders collapse in the dict.
8. Whether `query --json` streams or buffers the whole library in memory (it builds `dump` for *all* filtered photos before printing) — for 100k+ assets verify RSS; a Rust importer should stream per-asset.
9. `--download-missing` behavior end-to-end (Photos.app prompting, Automation permission, burst limitation) not exercised here.
10. `report .json` real record shape not observed (needs a successful export).

Artifacts left from this investigation in the workspace: `osxphotos_crash.log` (TCC evidence), this report. No library/cache writes outside `/tmp`.
