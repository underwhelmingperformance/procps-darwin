<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# Continuous integration

CI publishes the flake's packages, and the dependency builds that the checks
share, to a binary cache. It then runs `nix flake check` on a macOS runner,
which downloads the builds that are in its caches and builds the rest: usually
only the workspace's own crates and the checks. For the same source tree and
locked inputs, CI builds the same `aarch64-darwin` check derivations as
`nix flake check` on a developer's machine. The tests that read the live process
table can still behave differently on the runner, whose processes and
permissions differ.

## What CI publishes

`nix/cupboard.nix` makes a target of each package in `packages.aarch64-darwin`
and of each dependency build in `legacyPackages.aarch64-darwin.cargoArtifacts`:
the release build of the package's dependencies, the dev-profile build that
clippy, the tests and the documentation share, and the build that the Linux
clippy check uses. A new package is a new target, with no change to the
workflows. All targets are one cohort, which builds in one job on `macos-26`.

The checks are not targets. cupboard's workflow installs single-user Nix, so its
builds run as the runner's own user. macOS refuses the `pkill` test's sandbox
inside a Nix build, so the test falls back to a check of the process table. In
cupboard's builds that check finds other processes of the runner's user that
accept the test's signals, and the test fails. The `checks` job uses multi-user
Nix, whose builds run as Nix build users, and the test skips that check for a
Nix build user.

## The workflows

`.github/workflows/ci.yml` runs for pull requests, merge groups and pushes to
`main`:

- For a pull request from this repository and for a push to `main`, the `build`
  job calls [cupboard]'s `cupboard-flake-publish.yml`. It builds the targets and
  publishes them to the binary cache at
  `https://cupboard.supply/t/procps-darwin`. A pull request publishes to a cache
  of its own, which closes with the pull request. A push to `main` publishes to
  the default cache, from which users substitute. A merge group, and a pull
  request from a fork, publish nothing.
- The `checks` job runs `nix flake check --all-systems` with multi-user Nix,
  after `build` when `build` runs. It reads the default cache. For a pull
  request from this repository it also reads the pull request's cache. A merge
  group also reads the cache of the last pull request in the group, which its
  `head_ref` identifies. The `main` ruleset lets a merge group contain up to
  three pull requests. The dependency builds change only with the lock file or
  the build configuration, so a merge group usually downloads them from one of
  those caches. The flake check also checks the standard outputs that are not
  checks, such as the apps and the development shell, for every system. Nix does
  not check nix-darwin modules, so the `helper-module` check evaluates a
  nix-darwin system that enables the module and checks its launchd job.
- After a push to `main`, the `flakehub` job publishes the flake's source to
  [FlakeHub] as a rolling release, once `build` and `checks` have succeeded. The
  binaries stay in the cupboard cache.
- The `check` job passes when `checks` succeeded and every other job succeeded
  or was skipped. A failed or cancelled job makes it fail.

`.github/workflows/commit-messages.yml` lints the commit messages with
[wrapscallion], which is also the `commit-msg` hook. A flake check sees the
source tree without its history, so this lint is a workflow.
`.github/workflows/actions-lint.yml` runs `actionlint` and `zizmor`.

The `main` ruleset requires `check`, `actionlint`, `zizmor` and `lint`. It
requires no individual build job, so a new target needs no change to the
ruleset.

## The binary cache

The cache is the `procps-darwin` tenant of the cupboard deployment at
`cupboard.supply`. The `build` job calls cupboard's reusable workflow, and the
tenant's trust rules let that workflow publish for this repository with GitHub's
OIDC tokens, so the workflow needs no stored cupboard key. A webhook on the
repository tells the tenant when a pull request closes, and the tenant then
closes that pull request's cache. `cupboard github setup` creates the trust
rules and the webhook, and
`cupboard github check https://cupboard.supply/t/procps-darwin --repo underwhelmingperformance/procps-darwin`
reports whether the tenant accepts the job in the workflow file.

The `README` has the `nix.conf` lines that add the cache.

[cupboard]: https://github.com/underwhelmingperformance/cupboard
[FlakeHub]: https://flakehub.com/flake/underwhelmingperformance/procps-darwin
[wrapscallion]: https://github.com/underwhelmingperformance/wrapscallion
