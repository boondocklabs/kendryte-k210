# Releasing

## Repository and registry scope

The intended public source repository is `https://github.com/boondocklabs/kendryte-k210`.
Version 0.1.0 is the initial experimental release candidate. The crate is named
`kendryte-k210` (imported as `kendryte_k210`); this replaces the working name
`k210-hal`, which is already registered on crates.io. The replacement name was
available when checked during preparation, but has not been reserved or published.
The workflow below creates reviewable artifacts. It does not publish to crates.io
or create a GitHub Release automatically.

## Prepare a release

Run release commands from the workspace root. The HAL is the release package;
`embassy-kendryte` has `publish = false` and is excluded from release artifacts.
Release helper scripts live in `k210-hal/tools`; they use the shared root
`target` and `dist` directories. Keep the HAL’s standalone toolchain and target
configuration synchronized with their workspace copies.

1. Update `k210-hal/Cargo.toml` and `k210-hal/CHANGELOG.md` with the intended version and actual scope.
   Keep rust-toolchain.toml pinned; toolchain changes require rebuilding all
   examples. Retain the F/D target flags and LP64 ABI unless the PAC/runtime
   compatibility has been deliberately revalidated.
2. Run every check from `k210-hal/README.md` Development, plus the MSRV checks from CI.
   `cargo package --locked -p kendryte-k210` must verify a clean source package. The package
   allowlist includes the example models, test fixtures and their notices;
   build outputs, credentials, virtual environments and caches are excluded.
3. Review `cargo package -p kendryte-k210 --list`, `k210-hal/THIRD_PARTY.md` and `k210-hal/assets.json`. An asset
   checksum proves integrity, not permission: review the linked source/license
   when replacing a binary. Preserve the original notices and document changes.
4. Review the staged files and CI results. Distinguish recorded board results
   from any hardware tests actually repeated for this version. Attach current
   hardware logs if peripherals or clocks changed.
5. Commit the reviewed changes. Create an annotated `v<version>` tag only after
   the release candidate is accepted, then push it to the intended repository.

On a `v*` tag, `.github/workflows/release.yml` first runs the reusable CI checks,
then verifies that the tag matches `k210-hal/Cargo.toml`. It creates a source `.crate` and
an archive of the Maix Dock SRAM ELF examples, third-party notices, license files,
asset manifest and README, with SHA256SUMS covering both archives. Artifacts are
uploaded to that workflow run; no firmware is flashed and no public Release is
created. Review them, then attach the reviewed archives/checksums to a GitHub
Release with the matching changelog notes.

The workflow can also be run manually to build a release candidate; a manual run
does not create or move a tag. The `.crate` is a verified source archive, not a
claim that this package is registered or installable from crates.io.

For a future registry publication, confirm the package name/owner and run
`cargo publish --locked -p kendryte-k210 --dry-run` against the reviewed tag first. Publish only
after reviewing the resulting package and obtaining maintainer authorization.

## Initial repository setup

If there is no local Git history yet:

```sh
git init -b main
git add .
git diff --cached --stat
git diff --cached --check
git commit -m "Prepare initial K210 HAL release"
```

Create the public repository in the Boondock Labs GitHub organization, then add
its actual remote and push the reviewed branch. Do not overwrite an existing
remote repository or publish a tag before checking its current state. GitHub
creation, branch protection and release publication are maintainer actions.
