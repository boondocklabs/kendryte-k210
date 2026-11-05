# Kendryte K210 Rust workspace

Rust HAL and experimental Embassy integration for the Kendryte K210, developed
on a Sipeed Maix Dock M1W with its standard LCD, camera and microphone.

| Crate | Purpose |
| --- | --- |
| [`kendryte-k210`](k210-hal/README.md) | HAL with blocking APIs, optional async peripherals and SPI3 NOR flash, board examples, assets and tools. The package/import name remains `kendryte-k210` / `kendryte_k210`. |
| [`embassy-kendryte`](embassy-kendryte/README.md) | Experimental single/dual-hart Embassy executors, CLINT time driver and runtime examples using the HAL. |

The HAL is the default workspace member. Existing HAL-only Cargo commands can
run from the workspace root; add `--workspace` to check both crates. Build output
and the shared lockfile live at the workspace root. Release profiles and the
firmware toolchain/target flags also live here. The HAL includes matching
standalone build configuration for its source package.

```sh
cargo fmt --all --check
cargo test --locked --workspace --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo build --locked -p kendryte-k210 --release --all-features --examples --target riscv64imac-unknown-none-elf
cargo check --locked -p embassy-kendryte --target riscv64imac-unknown-none-elf
```

For board setup and peripheral APIs, see the [HAL documentation](k210-hal/README.md).
Its runner, asset and release tools now live in `k210-hal/tools`.
The [Embassy integration notes](embassy-kendryte/README.md) describe the current
limits and next steps. See [contributing](CONTRIBUTING.md) and
[release preparation](RELEASING.md) for repository checks and packaging.

Original code is licensed under MIT OR Apache-2.0. Third-party models and data
retain their own notices; see [THIRD_PARTY.md](k210-hal/THIRD_PARTY.md).
