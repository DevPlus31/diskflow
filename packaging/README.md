# Packaging and releases

How DiskFlow is built, released and published to Homebrew and winget. For maintainers.

| File | Purpose |
| --- | --- |
| `../.github/workflows/release.yml` | Builds, publishes the GitHub release, updates Homebrew and winget |
| `package.sh` | Packs one built binary into `dist/` as `.tar.gz` (or `.zip` on Windows) plus a SHA-256 |
| `render.sh` | Fills the version and checksums into the templates below |
| `homebrew/diskflow.rb` | Homebrew formula template |
| `winget/*.yaml` | winget manifest templates (`MustaphaBenchouk.DiskFlow`) |

## Release targets

| Platform | Target | Archive |
| --- | --- | --- |
| macOS, Apple silicon | `aarch64-apple-darwin` | `.tar.gz` |
| macOS, Intel | `x86_64-apple-darwin` | `.tar.gz` |
| Windows, x64 | `x86_64-pc-windows-msvc` | `.zip` |
| Windows, ARM64 | `aarch64-pc-windows-msvc` | `.zip` |
| Linux, x64 | `x86_64-unknown-linux-musl` | `.tar.gz` |
| Linux, ARM64 | `aarch64-unknown-linux-musl` | `.tar.gz` |

- **Linux** binaries are static (musl), so they run on any distribution regardless of its glibc version.
- **Windows** binaries link the C runtime statically (`.cargo/config.toml`), so they don't need the Visual C++ Redistributable.

## Cutting a release

1. Set `version` in `Cargo.toml` (e.g. `0.2.0`), run `cargo build` so `Cargo.lock` follows, and commit.
2. Tag and push:

   ```sh
   git tag v0.2.0
   git push origin main v0.2.0
   ```

The workflow then does the rest:

1. Checks the tag matches `Cargo.toml`.
2. Builds the six targets in parallel.
3. Publishes the GitHub release with generated notes and `SHA256SUMS`.
4. Pushes the new formula to the tap.
5. Opens a winget pull request.

A tag with a pre-release suffix (`v0.2.0-rc.1`, with `0.2.0-rc.1` in `Cargo.toml`) publishes a pre-release and skips Homebrew and winget.

**Build caching:** every push to `main` runs the same six release builds without publishing anything, and saves a cache per target. A tag build restores that cache, so it mostly recompiles DiskFlow itself rather than all dependencies. (GitHub lets a tag's run read caches saved on `main`, but not caches saved by earlier tags.)

## One-time setup

### Homebrew tap

1. Create a public repository named **`DevPlus31/homebrew-tap`**. An empty repository with a README is fine.
2. Create a fine-grained personal access token limited to that repository, with **Contents: Read and write**.
3. In `DevPlus31/diskflow` → Settings → Secrets and variables → Actions, add it as **`HOMEBREW_TAP_TOKEN`**.

Every non-pre-release tag then commits `Formula/diskflow.rb` to the tap, and users install with:

```sh
brew install devplus31/tap/diskflow
```

Without the secret, the release still succeeds. The Homebrew job only logs a warning.

### winget

winget only accepts automated updates for packages it already lists, so the first version is submitted by hand:

1. Push the first tag, e.g. `v0.1.0`, and let the release finish.
2. From that workflow run's summary page, download the **`packaging`** artifact. It contains `winget/manifests/m/MustaphaBenchouk/DiskFlow/0.1.0/`.
3. Fork [`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs), copy that folder to the same path in your fork, and open a pull request. Alternatively, on Windows:

   ```powershell
   winget validate --manifest <folder>
   wingetcreate submit <folder>
   ```

4. Wait for the pull request to be merged. That review can take a few days.

For later releases, automation takes over:

1. Create a **classic** personal access token with the `public_repo` scope. `winget-releaser` pushes to your fork of `winget-pkgs` and opens the pull request from it.
2. Add it as the **`WINGET_TOKEN`** repository secret.

Every later non-pre-release tag then opens the winget pull request automatically. Users install with:

```powershell
winget install MustaphaBenchouk.DiskFlow
```

## Testing the packaging locally

```sh
cargo build --release --target aarch64-apple-darwin
packaging/package.sh aarch64-apple-darwin v0.1.0     # -> dist/
```

`render.sh` needs a checksum for every target and fails if one is missing. To try it with one real archive, add placeholder lines for the other five targets to a copy of `SHA256SUMS`.
