# Repository 408 review

All 70 pinned tracked blobs are accounted for: 44 whole text files, 22 displayed thumbnail overviews, two license comparisons, one verified empty marker and one complete structural lockfile review. This does not establish full runtime or platform qualification.

Original core tests: 17 passed. Rust wrapper: seven tests and two doc-tests passed. Python binding: four unit tests passed on macOS/Python 3.12 with an explicit dynamic-lookup linker adapter. Destructive upstream tests ran only on owned copies.

Independent controls confirm repeated intermediate group entries, an incorrect even median in mHash (83 of 1000 selected cases), discarded Python sort order, PanicException for invalid selectors, and silent omission of undecodable images. The benchmark counter overcounts non-image files in mixed directories. Published speed claims lack equal-result/filter/workload qualification. No foreign algorithm or code was adopted.

The native fingerprint path uses neighboring luminance differences rather than this median; all 13 selected native pixel tests passed. This is a bounded applicability check, not completion of the library goal.
