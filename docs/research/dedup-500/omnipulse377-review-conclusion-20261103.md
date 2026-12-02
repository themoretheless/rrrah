# Omnipulse review at pinned commit

Commit: 40ea823bcfedafab8e219e3796bf078671e78cfd.

All 150 tracked files accounted by declared methods: 141 whole-text reads, 2 exact-byte license equivalences, 3 individually viewed JPEGs, 4 structurally parsed data/lock files. This is not all-file manual semantic review or full runtime qualification.

## Runtime evidence

- Original locked CPU Cargo gate: 16 substantive tests pass. Metal-disabled notice is separately classified.
- Apple M4 Max source-shader integration: FFT/DFT, 24 WST/CPU cases, explicit backend selection pass. Managed-memory guard returns early; unmatched-device case separately executed and passes.
- Original Metal-enabled library gate: 15 pass, 1 failure (auto backend expectation incorrectly assumes CPU).
- Eleven authored boundary lengths pass finite numerical parity. Same-input CPU/Metal coefficient digests differ in a separate original-API control.
- Original CPU audio CLI: 16-bit WAV works; valid 8-bit/24-bit WAV fail. Stereo [x,-x] and silence yield identical fingerprints after mono mixing.
- Exact original SW1 helper returns zero for [0,10,20] versus [0,20]; independent equal-weight empirical W1 is 10/3.
- Python CMake configuration fails because nvcc is absent. CUDA has not run. Source reading identifies independent CUDA buffer, output-count and ownership problems.

## Implications for rrrah

Keep byte identity, normalized pixel identity and approximate candidates separate. Fingerprint/cache recipes must specify transform parameters and backend numerical semantics. Channel mixing and resampling require explicit contracts and negative controls. Finite-value checks must precede interpreting a numeric score. Similarity metric tests need independent mathematical oracles, including unequal lengths and empty inputs. GPU qualification must record actual device, shader path and conditional test returns.

These are review findings and requirements for independent validation, not proof that every corresponding rrrah requirement is already met. No production source from this repository was adopted. Global quality, all-format/platform and 500-repository review requirements remain open.
