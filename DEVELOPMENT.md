# Development

Contributor and maintainer guide for `rawshift`. For library design rules see
[PRINCIPLES.md](PRINCIPLES.md); for test data see [TEST_FIXTURES.md](TEST_FIXTURES.md).

## Setup

Development uses the latest stable Rust ([`rust-toolchain.toml`](rust-toolchain.toml)),
installed by [rustup](https://rustup.rs). [mise](https://mise.jdx.dev) provides the
other pinned tools and runs every task:

```sh
mise trust && mise install
mise run setup   # register the git hooks
```

## Gates

Each gate is defined once, as a task in [`mise.toml`](mise.toml). The git hooks
([`hk.pkl`](hk.pkl)) and CI call the same tasks. `mise tasks` lists them all.

| Tier                    | When                 | Runs                                                                              |
| ----------------------- | -------------------- | --------------------------------------------------------------------------------- |
| pre-commit hook         | every commit         | formatting only, fixed and re-staged                                              |
| pre-push hook           | every push           | format check, and Clippy on default features                                      |
| `mise run verify`       | before a PR          | Clippy and tests with `rawshift-image/full`                                       |
| `mise run verify:heavy` | before a release     | MSRV, compile boundaries, docs, Miri, benchmarks, publish rehearsal               |

- Neither hook runs tests or downloads fixtures. `mise run test`, and so `verify`,
  does both.
- Builds are capped at four parallel jobs, so that a machine with about 7 GB of
  memory can build the workspace. Set `CARGO_BUILD_JOBS` to change it, e.g. `CARGO_BUILD_JOBS=12 mise run verify`.
- The MSRV is `rust-version` in the workspace `Cargo.toml`. `mise run check:msrv` checks it
  with `cargo +<msrv>`, against both the committed `Cargo.lock` and a fresh MSRV-aware
  resolution.
- `mise run check:publish` needs a clean working tree, because `cargo publish` does.
  While `Cargo.toml` takes gamut from git it only packages the crates and does not build
  them, because the published gamut may lack what they use.
  A Release PR fails that check, and the release job publishes nothing, until the patch is
  removed.
- `mise run test:libav` compares HEIC and video decode through the system's FFmpeg with the
  output of the `ffmpeg` command line. It needs FFmpeg 7, 8, or 9 with decoders for HEVC,
  H.264, VP9, AV1 (libdav1d), and ProRes and the encoders libx265, libx264, libvpx, libaom,
  SVT-AV1, `prores_ks`, and `prores_aw`,
  and fails without them, where `mise run test` skips the same tests. CI runs it
  on each of the three versions. When a new FFmpeg major version comes out, add its layout
  to `crates/rawshift-libav/src/sys.rs` and a row to that job.
- `mise run bench` shows that the benchmarks run. To compare two commits, follow
  [docs/BENCHMARKS.md](docs/BENCHMARKS.md#comparing-two-commits).

## Releasing

Releases are automated with [release-plz](https://release-plz.dev). It reads
[Conventional Commits](https://www.conventionalcommits.org) on `master` and proposes the
next version and changelog in a **Release PR**. Merging that PR, and nothing else,
publishes to crates.io, tags the commit, and creates a GitHub release.

### Model

- **One version, in lockstep.** The workspace has 34 publishable crates: the `rawshift`
  facade, `rawshift-core`, `rawshift-hwdec`, `rawshift-libav`, `rawshift-image`,
  21 `rawshift-image-*` crates, `rawshift-video`, and 7 `rawshift-video-*` crates. They share one version
  through `version.workspace = true` and are released together.
- **One changelog.** A single root [`CHANGELOG.md`](CHANGELOG.md) aggregates every crate's
  changes. The facade owns it through `changelog_include` in
  [`release-plz.toml`](release-plz.toml), so a new crate must be added to that list.
- **One tag and one GitHub release per version:** `vX.Y.Z`, owned by the facade.
- **Only a Release PR merge publishes.** With `release_always = false`, the release job does
  nothing on any other push to `master`. release-plz recognises its own PRs by their
  `release-plz-` branch prefix, so never use that prefix for another branch.
- **No stored publish token.** Publishing uses crates.io
  [Trusted Publishing](https://crates.io/docs/trusted-publishing) (OIDC). The workflow only
  needs `id-token: write`.

### Conventional commits → version bump

The project is pre-1.0, so breaking changes bump the **minor** version (not major):

| Commit prefix                         | Effect on `0.x`        |
| ------------------------------------- | ---------------------- |
| `fix:`                                | patch (`0.1.0→0.1.1`)  |
| `feat:`                               | minor (`0.1.0→0.2.0`)  |
| `feat!:` / `fix!:` / `BREAKING CHANGE:` | minor (pre-1.0)      |
| `chore:` `docs:` `refactor:` `test:` `ci:` `style:` `perf:` | no release (still listed in changelog where relevant) |

A bump to **any** crate moves the shared version, so all crates re-release at
the new version.

### Steady-state flow

1. Merge conventional-commit PRs into `master` as usual.
2. The `release-plz-pr` job opens or updates the **Release PR** ("chore: release vX.Y.Z"),
   which bumps `[workspace.package] version` and updates `CHANGELOG.md`. CI starts
   on it by itself, because the release app opens and updates the pull request.
3. Update the gallery's lockfile on the Release PR's branch. `examples/gallery` is outside
   the workspace, so release-plz leaves its `Cargo.lock` on the old crate versions, and the
   **Gallery** jobs fail until it is updated:

   ```sh
   cargo update --workspace --manifest-path examples/gallery/Cargo.toml
   git commit -m "chore(gallery): update the lockfile for the release" examples/gallery/Cargo.lock
   git push
   ```

   Do this last, because the next push to `master` makes release-plz rebuild the Release PR.
4. Check that CI passed on the Release PR's head commit, especially **Package (all
   publishable crates)** and **Gallery**, then merge it.
5. The `release-plz-release` job publishes the crates in dependency order, pushes the
   `vX.Y.Z` tag, and creates the GitHub release.

The Package job runs `cargo publish --workspace --dry-run`: it packages every crate and
builds each one from its package. The release job therefore publishes without building again
(`publish_no_verify`). That keeps 33 publishes inside the 30-minute life of the one
trusted-publishing token they share.

### Pre-release hardware verification

**CI does not test hardware decode, and cannot.** Hosted runners have no
dependable hardware decode block, and every hardware test in this repo skips
gracefully when no decoder is present — so a CI job would report green without
having decoded anything. CI covers the compile boundaries only (`mise run
check:boundaries`).

That makes hardware decode the one part of `rawshift` whose regressions are
invisible on `master`. The backstop is a manual gate:

> **Before merging a Release PR, a maintainer must run `mise run test:hw` on at
> least one machine per hardware backend that changed since the last release,
> and record the result in the Release PR.** A change to `rawshift-hwdec` that
> has not been run against real hardware is not releasable.

```sh
mise run test:hw
```

Read the output rather than trusting the exit code: tests that skip say so on
stderr, and a run where everything skipped verifies nothing. A good run names
the backend and the codecs it exercised, e.g. `VideoToolbox probe: available
codecs: [Hevc, Av1]`.

| Backend | Platform | What a run needs |
| --- | --- | --- |
| VideoToolbox | macOS (Apple silicon; AV1 needs M3 / A17 Pro or later) | `brew install ffmpeg libheif libavif` |
| VAAPI | Linux (gnu) with an Intel/AMD GPU, or NVIDIA via `nvidia-vaapi-driver` | a driver with H.264 and HEVC ([not Fedora's own](#vaapi-on-fedora)), `ffmpeg` with libx264 and libx265, a `/dev/dri/renderD*` node |
| MediaCodec | Android device or emulator, API 29+ | see the backend's own harness |

Codecs the machine cannot decode skip rather than fail — an Apple machine
older than M3 has no AV1 block, and that is expected, not a regression. What
must not happen is a *listed* codec failing to decode.

#### VAAPI on Fedora

Fedora builds Mesa without H.264 and HEVC, so on an AMD GPU its driver opens but offers
neither codec. The full driver is `mesa-va-drivers-freeworld` from
[RPM Fusion](https://rpmfusion.org/Configuration), as is an `ffmpeg` with libx264 and
libx265. `vainfo` shows what a driver decodes: look for `VAProfileH264High` and
`VAProfileHEVCMain` with `VAEntrypointVLD`.

A container has both without a change to the host. This is for an AMD GPU; an Intel GPU
needs another driver package.

```sh
podman build -t rawshift-vaapi - <<'EOF'
FROM registry.fedoraproject.org/fedora:45
RUN dnf -y install https://download1.rpmfusion.org/free/fedora/rpmfusion-free-release-45.noarch.rpm \
 && dnf -y install --allowerasing mesa-va-drivers-freeworld libva libva-utils ffmpeg cargo rust gcc
EOF

podman run --rm --device /dev/dri --group-add keep-groups --security-opt label=disable \
  -v "$PWD":/src -w /src -v rawshift-vaapi-target:/target -v rawshift-vaapi-cargo:/root/.cargo \
  -e CARGO_TARGET_DIR=/target -e RAWSHIFT_REQUIRE_VAAPI_H264=1 -e RAWSHIFT_REQUIRE_VAAPI_HEVC=1 \
  rawshift-vaapi sh -c 'vainfo; cargo test -p rawshift-hwdec --features hw --no-fail-fast \
    --test vaapi_video_device --test vaapi_device -- --nocapture'
```

The two variables make the video tests fail where they would skip.

## One-time setup

A GitHub App installed on this repository only, with Contents and Pull requests write, opens
the Release PR so that CI runs on it. Set its client ID as the `RELEASE_APP_CLIENT_ID`
variable and its private key as the `RELEASE_APP_PRIVATE_KEY` secret.

### Adding a crate

Trusted Publishing cannot create a crate: a Trusted Publisher can only be configured on a
crate that already exists. Before the first release that contains a new crate, a maintainer
publishes it by hand once:

1. Create a crates.io token with the `publish-new` scope and run `cargo login`.
2. From a scratch directory outside this repository, publish a minimal crate with the new
   name at version `0.0.0`, so that no real version number is used up. crates.io accepts 5
   new crates in a burst, then one every 10 minutes.
3. Configure its Trusted Publisher (crate → Settings → Trusted Publishing → Add GitHub):
   - Repository owner: `visualcommons`
   - Repository name: `rawshift`
   - Workflow filename: `release-plz.yml`
   - Environment: *(leave blank)*
4. Revoke the token (crates.io → Account Settings → API Tokens) and run `cargo logout`.
5. Add the crate to `changelog_include` in [`release-plz.toml`](release-plz.toml).

## Local / manual operations

- **Rehearse the publish:** `mise run check:publish`.
- **Preview the next release** without touching GitHub (run on a scratch branch):
  ```sh
  mise x release-plz -- release-plz update   # writes version + CHANGELOG.md changes locally
  git diff                                   # inspect, then `git checkout .` to discard
  ```
- **Emergency manual publish** (e.g. trusted publishing unavailable): with a token scoped to
  `publish-update`, run `cargo publish --workspace` on the merged Release PR's commit. Cargo
  publishes in dependency order. Then push the `vX.Y.Z` tag and create the GitHub release by
  hand.

## Troubleshooting

- **Release PR not appearing:** confirm that the release app is installed on this repository,
  that the `RELEASE_APP_CLIENT_ID` variable is set (the job is silently skipped while it is
  not), and that the `RELEASE_APP_PRIVATE_KEY` secret holds the app's private key. See
  [One-time setup](#one-time-setup). Then check that the commits since the last tag include a
  releasable type (`feat`/`fix`/breaking).
- **The release job says "current commit is not from a release PR":** expected on every push
  that is not a Release PR merge.
- **Publishing a crate fails on authentication or a missing crate:** it was never published
  by hand, or it has no Trusted Publisher. See [Adding a crate](#adding-a-crate).
- **Publish fails mid-way:** re-run the failed `release-plz-release` job on the Release PR's
  merge commit. release-plz skips the crates already published and continues with the rest,
  and the tag and GitHub release come last because the facade depends on every other crate.
- **A crate didn't bump with the others:** verify all crates use
  `version.workspace = true`; if a crate still lags, add `version_group = "rawshift"`
  to every `[[package]]` block in [`release-plz.toml`](release-plz.toml).
- **Duplicated `# Changelog` header after a release:** the changelog must always
  keep at least one `## [x.y.z]` section. If reset to a header only (no version),
  release-plz prepends a fresh header on the next release. Keep the `0.1.0`
  section, or start the file empty and let release-plz create it.
