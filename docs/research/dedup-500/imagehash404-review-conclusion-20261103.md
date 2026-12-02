# Image-Hashing-Tools pinned review conclusion

Commit: b7d17d2d8bd27687c73db7b30996b26be6ebeb59.

All 88 tracked blobs accounted: 86 whole text files, including nested license checked against the fully read root license, and two original PNGs visually inspected. Every recorded SHA256 and Git blob SHA1 reverified. Detailed evidence: imagehash404-source-review-v17-20261103.json and its linked control receipts.

All 50 library and 15 CLI Java sources compiled with JDK21; library also compiled with --release8, which does not qualify Java8 execution. Authored controls expose hash serialization/packing, image boundaries/color, store return values, pipeline error reporting and CLI parsing defects. Five-vertex exhaustive vertex-cover controls produce valid covers on all1024 graphs, with245 nonminimal and input edge mutation. No foreign code adopted.

Useful requirements for rrrah: distinguish byte identity from pixel equality and similarity; preserve decode/scan failure diagnostics; independent bit/resize/distance oracles; make partial results explicit; validate options and resource/cancellation behavior. Existing native controls remain separate evidence, not a claim of complete adoption or qualification.

Original full upstream suite was not executed. JNI VPTree is absent locally; network-heavy tests and hardcoded benchmark/GUI/action entrypoints were not run. Static concurrency findings are not runtime reproductions. Broad precision/recall, arbitrary-size resource bounds and platform coverage remain open. Repository review completion does not complete the library goal.
