# Repository 403: nihas101/pHash

Pinned commit: `e98831e34240417a8d5f9006407dc2ea43c906b8`.

All114 tracked blobs are accounted for:22 whole-text reads and92 images visually inspected on six labeled thumbnail sheets. Original blobs were Git-hash verified. Review complete by declared methods; full_manual_review=false because images were not individually inspected at full resolution.

The complete eight-namespace original suite passed on macOS, JDK21 and Clojure1.10.0:123 tests,1024 assertions. Runtime dependencies were acquired in an isolated folder and checked against published jar hashes; original source remained unchanged. This does not qualify Java8 or other platforms.

Independent controls changed the decision:

- The DCT test comparator ignores length mismatch; its empty reference passes any result. An exact-form Clojure control reproduces this flaw.
- On one authored nonconstant32x32 matrix, all1024 original DCT coefficients match half of SciPy orthonormal DCT-II within4.01e-12. The scale difference is a convention, not itself an error.
- Original four algorithms were executed on all92 fixtures. All4186 unordered pairs per algorithm were evaluated, with138 same-stem and4048 different-stem pairs. The filename stems are operational labels, not independent semantic ground truth.
- wHash produced649 zero-distance different-stem pairs. Its different-stem distances span only0..7. Do not adopt this implementation as a reliable duplicate filter.
- aHash/dHash/pHash had no exact different-stem collisions in this finite corpus, but threshold increases trade recall against false matches. This does not calibrate a general threshold.
- Original rotd tests check self-distance only. Explicit original-vs-rotd distances for all23 families are now included in the authored corpus receipt.

Decision: reference only; no source or algorithm copied into rrrah. Preserve independent numerical oracles, recipe identity and explicit threshold semantics.

Native follow-up:24 existing pixels/visual tests passed on current local no-default build. These cover exact identity separation from zero-distance candidates, low-information flags, inclusive radius, dense collisions and cancellation. No universal corpus or whole-library qualification follows.

Global review and library-coverage objective remain incomplete. Next selected repository:404, apaz-cli/Image-Hashing-Tools.
