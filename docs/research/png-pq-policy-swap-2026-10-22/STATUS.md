# PNG PQ display-policy swap isolation — verified

Date: 2026-10-22. Final result: `narrow_png_pq_white_policies_remain_distinct_through_count_one_swap`
passed 1/0 ignored/0 failed, and the full app gate passed 297/84 ignored/0 failed.
The test uses the authored 16-bit chromatic/alpha narrow-PQ PNG, white policies
100/200, one RAM entry and two disk entries; it checks RGB halving with unchanged
alpha, four alternating no-decode swap restores, bit-exact matching to each
policy's prior output, expected read increments, stable managed weight and final
zero root credit.

Preserved rejected setup: with a one-frame restore quota the visible restored
frame leaves no space for its replacement, so `ImageSwapCache::try_get` refused
the decoder-forbidden restore path. The corrected test keeps count-one/one-frame
RAM plus a two-entry disk index but gives the restore pool two frame weights.
That failure log and the current conclusion are in `REPORT.md`; the intermediate
"prepared" and paused-build narrative is removed as historical execution noise.
