# Repository 402: prezis/scraperx

Pinned commit: `d3d5b2910e0f9fd8ae04f71fa977e64e52aac7ac`.

All 152 tracked blobs are accounted for: 151 whole-text reads (including two empty typing markers), and one structural TOML inventory of uv.lock. Git blob hashes were rechecked. This is completion by declared review methods; full_manual_review remains false because the lock file was not manually read line by line.

The repository is primarily a web-data collection library. Its avatar pHash component is reference material, not a qualified general duplicate-file engine. No production rrrah code was adopted from it.

Useful requirements reinforced by the review:

- Treat perceptual matches as candidates; use independent content confirmation for exact identity. Authored different solid-color PNGs collided under the original pHash.
- Include the algorithm, decoding and processing recipe in persistent fingerprint keys. The foreign avatar cache does not identify its SHA256 fallback versus pHash recipe; URL-only fetch cache also mixes representations.
- Preserve unknown, failed, skipped and incomplete states. Several foreign adapters flatten those states into empty lists, zero counters or successful CLI exits.
- Budget raw input work, body bytes, recursion, time and persistent storage explicitly. Configuring SQLite journal_size_limit did not impose a hard WAL cap in the real pinned-reader control.
- Preserve provenance and verify output durability. Distinct URL slugs can collide; multi-file JSONL batches are not transactional; a mid-batch render defect can leave a stale digest.

Runtime evidence comprises 930 selected original test pass events across separate recorded campaigns, plus authored local controls, real tiny image/PDF/video/SQLite checks, a locally built wheel and isolated import checks. This is not a single full-suite run. Some campaigns required documented output-path or DNS isolation; live smoke/dependency canaries remain skipped. Existing negative evidence and all receipt limitations remain in the source audit.

External workflow documents were read as data only. Their account, deployment, historical vulnerability, private-dataset and performance claims were not executed or independently validated.

The global objective and review of all 500 repositories remain incomplete. Next selected repository is 403, nihas101/pHash.
