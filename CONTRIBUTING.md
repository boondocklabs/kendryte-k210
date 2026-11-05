# Contributing

This HAL is experimental. Keep changes small, document register assumptions and
preserve peripheral/pad ownership. Read the HAL README's runtime and clock contracts
before changing MMIO, DMA or interrupt handling. Cite primary hardware/SDK
references for register changes and retain upstream copyright notices.

## Checks

Install Rust through rustup, clone the repository, and run `rustup show` in its
root to install the pinned toolchain, components and RISC-V target. The complete
local check list is in `k210-hal/README.md`. Use `--workspace` for checks
that should also cover the experimental `embassy-kendryte` crate. CI runs the same host/library/example tests,
formatting, Clippy, documentation, RISC-V builds and package verification.
The HAL library's MSRV is checked on its isolated Cargo source package with
`cargo +1.75.0 check --locked --lib` and its RISC-V counterpart. Cargo 1.75 cannot
resolve the experimental crate's edition-2024 dependencies; see the MSRV job in
`.github/workflows/ci.yml` for package extraction and commands. The optional
HAL `async` feature is checked separately with Rust 1.81.0 on host/RISC-V. Python release checks use only the standard library.

Hardware tests are opt-in. Set up `.venv` using `k210-hal/tools/requirements.txt`, choose
your serial device and run the documented SRAM runner. It takes over the board
until reset and never requests flash writes. Do not connect incompatible external
loads to pads used by a test. CI has no board and does not run serial tools.

## Changes and reports

Describe the problem, resulting behavior and relevant verification in pull
requests. For a hardware report, include board/sensor/panel revisions, crystal
and configured CPU/peripheral clocks, Rust version, example/build command,
expected behavior, actual behavior and a minimal serial log. State explicitly
whether a result was observed on hardware or only checked on a host.

Use meaningful tests for arithmetic, buffer layout and error behavior. For MMIO
changes, build all RISC-V examples and explain what physical validation was
performed. Preserve the SRAM runner's no-flash-write behavior. Add or update the
changelog and relevant documentation when behavior or public APIs change.

Keep credentials, personal paths, flash dumps and captured audio/images out of
issues, fixtures and commits. Binary test assets need provenance, a redistribution
license and an entry in `k210-hal/assets.json`. `python3 k210-hal/tools/check_release.py` checks
these assets and the package manifest before release.

Contributions to original code use MIT OR Apache-2.0 unless explicitly agreed
otherwise. Independently licensed third-party material keeps its own notices;
see `k210-hal/THIRD_PARTY.md`. Do not apply the project's license to material you do not own.
